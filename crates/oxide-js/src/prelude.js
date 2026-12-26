// Oxide's Web API layer, built on the native `__oxide` primitives (node ids + strings).
(function (global) {
  'use strict';
  const O = global.__oxide;
  delete global.__oxide;

  // ---------------------------------------------------------------- wrappers
  const cache = new Map();          // node id -> wrapper (stable identity)
  const fragments = new Set();      // ids of DocumentFragment stand-ins
  const listeners = new WeakMap();  // target -> Map(type -> [{fn, capture, once}])
  const handlerProps = new WeakMap(); // target -> Map(type -> fn) for `el.onclick = …`
  const compiled = new Map();       // inline handler source -> Function
  let readyState = O.isInitial() ? 'complete' : 'loading';
  let currentScript = null;
  // What the realms of same-origin windows ask of each other. Every node leads to its
  // realm's: `foreign(n)` is that of a node from another window.
  const realm = { id: O.realm(), window: global };
  const foreign = (n) => (n !== null && n !== undefined && typeof n.__oxideId === 'number' && n.__oxideRealm !== realm ? n.__oxideRealm : null);
  Object.defineProperty(global, '__oxide_realm', { value: realm });
  const windowRealm = (w) => (w && w.__oxide_realm) || realm;

  // A node's document: the page, or a separate one for subtrees rooted in a template's
  // contents (the inert "template contents owner document") or in a `createHTMLDocument`
  // / `DOMParser` document. Only the page has a browsing context, so only it creates
  // custom elements upgraded (Polymer builds `<dom-repeat>`s in template contents with
  // `ownerDocument.createElement` and copies binding text onto them).
  const otherDocuments = new Map(); // root node id -> document
  function nodeDocument(id) {
    for (let p = O.parent(id); p !== null; p = O.parent(id)) id = p;
    return otherDocuments.get(id) || document;
  }
  let inertDocument = null;
  const templateOwnerDocument = () => inertDocument || (inertDocument = createDetachedDocument());

  function wrap(id) {
    if (id === null || id === undefined || id < 0) return null;
    let w = cache.get(id);
    if (w) return w;
    w = Object.create(protoOf(id));
    setId(w, id);
    return w;
  }
  const setId = (w, id) => { Object.defineProperty(w, '__oxideId', { value: id, configurable: true }); cache.set(id, w); };
  function protoOf(id) {
    const t = O.nodeType(id);
    return t === 1 ? (fragments.has(id) ? DocumentFragment.prototype : O.shadowHost(id) !== null ? ShadowRoot.prototype : elementProto(id))
      : t === 3 ? Text.prototype : t === 8 ? Comment.prototype : t === 9 ? Document.prototype : t === 10 ? DocumentType.prototype : Node.prototype;
  }
  // Node lists are objects with indexes and a length, and not arrays: pages copy a list
  // unless it is one (`x instanceof Array ? x : [...x]`). What `querySelectorAll` answers
  // stays as it is; `live` ones follow the document. The array methods below `values` are
  // for this file's own use.
  class NodeList {
    item(i) { return this[i >>> 0] ?? null; }
    get [Symbol.toStringTag]() { return 'NodeList'; }
  }
  class HTMLCollection {
    item(i) { return this[i >>> 0] ?? null; }
    namedItem(name) {
      const k = String(name);
      return (k && this.find((e) => e.getAttribute('id') === k || e.getAttribute('name') === k)) || null;
    }
    get [Symbol.toStringTag]() { return 'HTMLCollection'; }
  }
  class FileList {
    item(i) { return this[i >>> 0] ?? null; }
    get [Symbol.toStringTag]() { return 'FileList'; }
  }
  for (const List of [NodeList, HTMLCollection, FileList])
    for (const k of [Symbol.iterator, 'forEach', 'entries', 'keys', 'values', 'at', 'every', 'filter', 'find', 'findIndex', 'includes', 'indexOf', 'join', 'map', 'reduce', 'slice', 'some'])
      Object.defineProperty(List.prototype, k, { value: Array.prototype[k], writable: true, configurable: true });
  function listOf(List, items) {
    const list = Object.create(List.prototype);
    fill(list, items);
    return list;
  }
  function fill(list, items) {
    for (let i = items.length; i < list.length; i++) delete list[i];
    for (let i = 0; i < items.length; i++) list[i] = items[i];
    Object.defineProperty(list, 'length', { value: items.length, writable: true, configurable: true });
  }
  const wrapAll = (ids) => listOf(NodeList, (ids || []).map(wrap));
  const liveLists = new WeakMap(); // whose -> { key: list }
  const idsOf = (nodes) => nodes.map((n) => n.__oxideId);
  const isIndex = (k) => typeof k === 'string' && /^(0|[1-9]\d*)$/.test(k);
  // A list that is brought up to date when it's looked at, if the document has changed (or,
  // `tree`, more of it than attributes). `ids()` finds what is in it.
  function live(whose, key, List, tree, ids) {
    let lists = liveLists.get(whose);
    if (!lists) liveLists.set(whose, (lists = new Map()));
    const known = lists.get(key);
    if (known) return known;
    const items = listOf(List, []);
    let version = -1, was = [];
    const sync = () => {
      const v = O.version(tree);
      if (v === version) return;
      version = v;
      const now = ids();
      if (now.length === was.length && now.every((id, i) => id === was[i])) return;
      was = now;
      fill(items, now.map(wrap));
    };
    const list = new Proxy(items, {
      get(t, k) {
        sync();
        if (List === HTMLCollection && typeof k === 'string' && !(k in t) && !isIndex(k)) return t.namedItem(k) || undefined;
        return Reflect.get(t, k);
      },
      has(t, k) { sync(); return k in t; },
      set(t, k, v) { return isIndex(k) || k === 'length' ? false : Reflect.set(t, k, v); },
      deleteProperty(t, k) { sync(); return isIndex(k) ? !(k in t) : delete t[k]; },
      ownKeys(t) { sync(); return Reflect.ownKeys(t); },
      getOwnPropertyDescriptor(t, k) { sync(); return Reflect.getOwnPropertyDescriptor(t, k); },
    });
    lists.set(key, list);
    return list;
  }
  // A collection that also answers to its elements' names and ids (`form.elements.email`).
  function namedCollection(List, items) {
    const list = listOf(List, items);
    for (const e of items)
      for (const k of [e.getAttribute('id'), e.getAttribute('name')])
        if (k && !(k in list)) Object.defineProperty(list, k, { value: list.namedItem(k), configurable: true });
    return list;
  }
  function idOf(n) {
    if (n === null || n === undefined || typeof n.__oxideId !== 'number') throw new TypeError('Argument is not a Node');
    return n.__oxideId;
  }

  class DOMException extends Error {
    constructor(message = '', name = 'Error') { super(message); Object.defineProperty(this, 'name', { value: String(name), configurable: true, writable: true }); }
    get code() { return domExceptionCodes[this.name] || 0; }
  }
  const domExceptionCodes = {};
  for (const [name, code] of [['IndexSize', 1], ['HierarchyRequest', 3], ['WrongDocument', 4], ['InvalidCharacter', 5], ['NoModificationAllowed', 7],
    ['NotFound', 8], ['NotSupported', 9], ['InUseAttribute', 10], ['InvalidState', 11], ['Syntax', 12], ['InvalidModification', 13], ['Namespace', 14],
    ['InvalidAccess', 15], ['TypeMismatch', 17], ['Security', 18], ['Network', 19], ['Abort', 20], ['URLMismatch', 21], ['QuotaExceeded', 22],
    ['Timeout', 23], ['InvalidNodeType', 24], ['DataClone', 25]]) {
    domExceptionCodes[name + 'Error'] = code;
    const constant = name.replace(/([a-z])([A-Z])/g, '$1_$2').toUpperCase() + '_ERR';
    for (const o of [DOMException, DOMException.prototype]) Object.defineProperty(o, constant, { value: code, enumerable: true });
  }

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
      this._stop = false;
      this._stopNow = false;
      this._passive = false;
      this._path = [];
    }
    preventDefault() { if (this.cancelable && !this._passive) this.defaultPrevented = true; }
    stopPropagation() { this._stop = true; }
    stopImmediatePropagation() { this._stop = true; this._stopNow = true; }
    get returnValue() { return !this.defaultPrevented; }
    set returnValue(v) { if (!v) this.preventDefault(); }
    get cancelBubble() { return this._stop; }
    set cancelBubble(v) { if (v) this._stop = true; }
    get srcElement() { return this.target; }
    composedPath() { return this._path.slice(); }
    initEvent(type, bubbles, cancelable) { this.type = type; this.bubbles = !!bubbles; this.cancelable = !!cancelable; }
  }
  for (const [k, value] of [['NONE', 0], ['CAPTURING_PHASE', 1], ['AT_TARGET', 2], ['BUBBLING_PHASE', 3]])
    for (const o of [Event, Event.prototype]) Object.defineProperty(o, k, { value, enumerable: true });
  class CustomEvent extends Event {
    constructor(t, i = {}) { super(t, i); this.detail = i.detail === undefined ? null : i.detail; }
    initCustomEvent(type, bubbles, cancelable, detail) { this.initEvent(type, bubbles, cancelable); this.detail = detail === undefined ? null : detail; }
  }
  class UIEvent extends Event {
    constructor(t, i = {}) { super(t, i); this.view = i.view || null; this.detail = i.detail || 0; this.which = i.which || 0; }
    initUIEvent(type, bubbles, cancelable, view, detail) { this.initEvent(type, bubbles, cancelable); this.view = view || null; this.detail = detail || 0; }
  }
  const modifierState = (e, k) => ({ Control: e.ctrlKey, Shift: e.shiftKey, Alt: e.altKey, Meta: e.metaKey }[k] || false);
  class MouseEvent extends UIEvent {
    constructor(t, i = {}) {
      super(t, i);
      for (const k of ['clientX', 'clientY', 'screenX', 'screenY', 'pageX', 'pageY', 'offsetX', 'offsetY', 'movementX', 'movementY', 'button', 'buttons'])
        this[k] = i[k] || 0;
      for (const k of ['ctrlKey', 'shiftKey', 'altKey', 'metaKey']) this[k] = !!i[k];
      this.relatedTarget = i.relatedTarget || null;
      if (!i.which) this.which = this.button + 1;
      Object.defineProperties(this, { x: { value: this.clientX, writable: true, configurable: true }, y: { value: this.clientY, writable: true, configurable: true } });
    }
    get x() { return this.clientX; }
    get y() { return this.clientY; }
    getModifierState(k) { return modifierState(this, k); }
  }
  class PointerEvent extends MouseEvent {
    constructor(t, i = {}) {
      super(t, i);
      this.pointerId = i.pointerId || 1; this.pointerType = i.pointerType || 'mouse'; this.isPrimary = i.isPrimary ?? true;
      this.width = i.width || 1; this.height = i.height || 1; this.pressure = i.pressure || 0; this.tiltX = i.tiltX || 0; this.tiltY = i.tiltY || 0;
    }
    getCoalescedEvents() { return []; }
    getPredictedEvents() { return []; }
  }
  class WheelEvent extends MouseEvent {
    get wheelDeltaX() { return -2.5 * this.deltaX; } get wheelDeltaY() { return -2.5 * this.deltaY; }
    get wheelDelta() { return this.wheelDeltaY || this.wheelDeltaX; }
    constructor(t, i = {}) { super(t, i); this.deltaX = i.deltaX || 0; this.deltaY = i.deltaY || 0; this.deltaZ = i.deltaZ || 0; this.deltaMode = i.deltaMode || 0; }
  }
  Object.assign(WheelEvent, { DOM_DELTA_PIXEL: 0, DOM_DELTA_LINE: 1, DOM_DELTA_PAGE: 2 });
  class DragEvent extends MouseEvent { constructor(t, i = {}) { super(t, i); this.dataTransfer = i.dataTransfer || null; } }
  // Legacy key codes for the keys whose `key` doesn't give them directly.
  const keyCodes = { Backspace: 8, Tab: 9, Enter: 13, Shift: 16, Control: 17, Alt: 18, Pause: 19, CapsLock: 20, Escape: 27, ' ': 32,
    PageUp: 33, PageDown: 34, End: 35, Home: 36, ArrowLeft: 37, ArrowUp: 38, ArrowRight: 39, ArrowDown: 40, Insert: 45, Delete: 46,
    Meta: 91, ContextMenu: 93, ';': 186, '=': 187, ',': 188, '-': 189, '.': 190, '/': 191, '`': 192, '[': 219, '\\': 220, ']': 221, "'": 222 };
  function legacyKeyCode(key) {
    if (key in keyCodes) return keyCodes[key];
    if (/^F([1-9]|1[0-2])$/.test(key)) return 111 + Number(key.slice(1));
    return key.length === 1 ? key.toUpperCase().charCodeAt(0) : 0;
  }
  class KeyboardEvent extends UIEvent {
    constructor(t, i = {}) {
      super(t, i);
      this.key = i.key || ''; this.code = i.code || ''; this.repeat = !!i.repeat; this.location = i.location || 0; this.isComposing = !!i.isComposing;
      for (const k of ['ctrlKey', 'shiftKey', 'altKey', 'metaKey']) this[k] = !!i[k];
      this.keyCode = i.keyCode ?? legacyKeyCode(this.key);
      this.charCode = i.charCode ?? (t === 'keypress' && this.key.length === 1 ? this.key.charCodeAt(0) : 0);
      if (!i.which) this.which = t === 'keypress' ? this.charCode : this.keyCode;
    }
    getModifierState(k) { return modifierState(this, k); }
  }
  Object.assign(KeyboardEvent, { DOM_KEY_LOCATION_STANDARD: 0, DOM_KEY_LOCATION_LEFT: 1, DOM_KEY_LOCATION_RIGHT: 2, DOM_KEY_LOCATION_NUMPAD: 3 });
  class FocusEvent extends UIEvent { constructor(t, i = {}) { super(t, i); this.relatedTarget = i.relatedTarget || null; } }
  class InputEvent extends UIEvent {
    constructor(t, i = {}) { super(t, i); this.data = i.data ?? null; this.inputType = i.inputType || ''; this.isComposing = !!i.isComposing; this.dataTransfer = i.dataTransfer || null; }
    getTargetRanges() { return []; }
  }
  class CompositionEvent extends UIEvent { constructor(t, i = {}) { super(t, i); this.data = i.data ?? ''; } }
  class TouchEvent extends UIEvent {
    constructor(t, i = {}) {
      super(t, i);
      this.touches = i.touches || []; this.targetTouches = i.targetTouches || []; this.changedTouches = i.changedTouches || [];
      for (const k of ['ctrlKey', 'shiftKey', 'altKey', 'metaKey']) this[k] = !!i[k];
    }
  }
  class ErrorEvent extends Event {
    constructor(t, i = {}) { super(t, i); this.message = i.message || ''; this.filename = i.filename || ''; this.lineno = i.lineno || 0; this.colno = i.colno || 0; this.error = i.error ?? null; }
  }
  class ProgressEvent extends Event { constructor(t, i = {}) { super(t, i); this.loaded = i.loaded || 0; this.total = i.total || 0; this.lengthComputable = !!i.lengthComputable; } }
  class AnimationEvent extends Event { constructor(t, i = {}) { super(t, i); this.animationName = i.animationName || ''; this.elapsedTime = i.elapsedTime || 0; this.pseudoElement = i.pseudoElement || ''; } }
  class TransitionEvent extends Event { constructor(t, i = {}) { super(t, i); this.propertyName = i.propertyName || ''; this.elapsedTime = i.elapsedTime || 0; this.pseudoElement = i.pseudoElement || ''; } }
  class ClipboardEvent extends Event { constructor(t, i = {}) { super(t, i); this.clipboardData = i.clipboardData || null; } }
  class PopStateEvent extends Event { constructor(t, i = {}) { super(t, i); this.state = i.state ?? null; this.hasUAVisualTransition = false; } }
  class HashChangeEvent extends Event { constructor(t, i = {}) { super(t, i); this.oldURL = i.oldURL || ''; this.newURL = i.newURL || ''; } }
  class PageTransitionEvent extends Event { constructor(t, i = {}) { super(t, i); this.persisted = !!i.persisted; } }
  class BeforeUnloadEvent extends Event {}
  class PromiseRejectionEvent extends Event { constructor(t, i = {}) { super(t, i); this.promise = i.promise; this.reason = i.reason; } }
  class SubmitEvent extends Event { constructor(t, i = {}) { super(t, i); this.submitter = i.submitter || null; } }
  class FormDataEvent extends Event { constructor(t, i = {}) { super(t, i); this.formData = i.formData; } }
  class ToggleEvent extends Event { constructor(t, i = {}) { super(t, i); this.oldState = i.oldState || ''; this.newState = i.newState || ''; } }
  class MediaQueryListEvent extends Event { constructor(t, i = {}) { super(t, i); this.media = i.media || ''; this.matches = !!i.matches; } }
  class SecurityPolicyViolationEvent extends Event {
    constructor(t, i = {}) {
      super(t, i);
      for (const k of ['documentURI', 'referrer', 'blockedURI', 'violatedDirective', 'effectiveDirective', 'originalPolicy', 'sourceFile', 'sample', 'disposition'])
        this[k] = i[k] || '';
      this.statusCode = i.statusCode || 0; this.lineNumber = i.lineNumber || 0; this.columnNumber = i.columnNumber || 0;
    }
  }

  function listenerMap(target, create) {
    let m = listeners.get(target);
    if (!m && create) { m = new Map(); listeners.set(target, m); }
    return m;
  }

  // Which nodes have `wheel` listeners that could cancel scrolling: the browser waits for
  // the page only over those. The document stands for listeners on the window too.
  const wheelTypes = new Set(['wheel', 'mousewheel']);
  const isWholePage = (t) => t === global || t === document || t === document.documentElement || t === document.body;
  const wheelNodes = new Set();
  let wheelNodesQueued = false;
  function wheelListenersChanged(target) {
    const id = target === global ? 0 : target.__oxideId;
    if (typeof id !== 'number') return;
    const m = listenerMap(target, false), props = handlerProps.get(target);
    const active = [...wheelTypes].some((t) => (m && (m.get(t) || []).some((l) => !l.passive)) || (props && typeof props.get(t) === 'function'));
    if (active === wheelNodes.has(id)) return;
    if (active) wheelNodes.add(id); else wheelNodes.delete(id);
    if (wheelNodesQueued) return;
    wheelNodesQueued = true;
    setTimeout(() => { wheelNodesQueued = false; O.wheelListeners([...wheelNodes]); }, 0);
  }

  class EventTarget {
    addEventListener(type, fn, opts) {
      if (!fn) return;
      const capture = typeof opts === 'boolean' ? opts : !!(opts && opts.capture);
      const once = !!(opts && typeof opts === 'object' && opts.once);
      const signal = opts && typeof opts === 'object' ? opts.signal : undefined;
      if (signal && signal.aborted) return;
      type = String(type);
      const m = listenerMap(this, true);
      const list = m.get(type) || [];
      if (!list.some((l) => l.fn === fn && l.capture === capture)) {
        // Browsers don't wait for listeners on the whole page before scrolling.
        const passive = !!(opts && opts.passive !== undefined ? opts.passive : wheelTypes.has(type) && isWholePage(this));
        list.push({ fn, capture, once, passive });
        if (signal) signal.addEventListener('abort', () => this.removeEventListener(type, fn, capture), { once: true });
      }
      m.set(type, list);
      if (wheelTypes.has(type)) wheelListenersChanged(this);
    }
    removeEventListener(type, fn, opts) {
      const capture = typeof opts === 'boolean' ? opts : !!(opts && opts.capture);
      const m = listenerMap(this, false);
      if (!m || !m.has(type)) return;
      m.set(type, m.get(type).filter((l) => !(l.fn === fn && l.capture === capture)));
      if (wheelTypes.has(type)) wheelListenersChanged(this);
    }
    dispatchEvent(ev) { return dispatch(this, ev); }
  }

  // The next node on an event's path. A shadow root leads to its host for composed
  // events (all trusted UI events are).
  function parentTarget(t, ev) {
    if (t === global) return null;
    if (t === document) return global;
    if (typeof t.__oxideId === 'number') {
      const p = O.parent(t.__oxideId);
      if (p !== null) return wrap(p);
      const h = O.shadowHost(t.__oxideId);
      return h !== null && (!ev || ev.composed || ev.isTrusted) ? wrap(h) : null;
    }
    return null;
  }

  const ofWindow = new Set(['blur', 'error', 'focus', 'load', 'resize', 'scroll', 'afterprint', 'beforeprint', 'beforeunload', 'hashchange', 'languagechange',
    'message', 'messageerror', 'offline', 'online', 'pagehide', 'pageshow', 'popstate', 'rejectionhandled', 'storage', 'unhandledrejection', 'unload']);
  function inlineHandler(target, type) {
    const props = handlerProps.get(target);
    // `el.onload = null` also takes back what the attribute says.
    if (props && props.has(type)) return typeof props.get(type) === 'function' ? props.get(type) : null;
    // `<body onload>` and a few more are the window's.
    if (target === global && ofWindow.has(type)) {
      const body = document.body;
      if (body && body.hasAttribute('on' + type)) target = body;
    } else if (ofWindow.has(type) && target instanceof H.HTMLBodyElement) return null;
    if (target === global && typeof global['on' + type] === 'function') return global['on' + type];
    if (typeof target.__oxideId === 'number' && O.nodeType(target.__oxideId) === 1) {
      const src = O.getAttr(target.__oxideId, 'on' + type);
      if (src !== null && !O.noScripts()) {
        let f = compiled.get(src);
        if (!f) {
          // It sees its element's, form's and document's properties as variables.
          try { f = new Function('event', `with (this.ownerDocument || {}) with (this.form || {}) with (this) {\n${src}\n}`); } catch (e) { reportError(e); return null; }
          compiled.set(src, f);
        }
        return f;
      }
    }
    return null;
  }

  function invoke(target, ev, phase) {
    ev.currentTarget = target;
    ev.eventPhase = phase;
    const m = listenerMap(target, false);
    const list = m && m.get(ev.type) ? m.get(ev.type).slice() : [];
    for (const l of list) {
      if (phase === 1 && !l.capture) continue;
      if (phase === 3 && l.capture) continue;
      if (l.once) target.removeEventListener(ev.type, l.fn, l.capture);
      ev._passive = l.passive;
      try {
        if (typeof l.fn === 'function') l.fn.call(target, ev);
        else if (l.fn && typeof l.fn.handleEvent === 'function') l.fn.handleEvent(ev);
      } catch (e) { reportError(e); }
      ev._passive = false;
      if (ev._stopNow) return;
    }
    if (phase !== 1) {
      const h = inlineHandler(target, ev.type);
      if (h) {
        try {
          // `window.onerror(message, source, line, column, error)`: true means handled.
          if (target === global && ev.type === 'error' && ev instanceof ErrorEvent) {
            if (h.call(target, ev.message, ev.filename, ev.lineno, ev.colno, ev.error) === true) ev.preventDefault();
          } else if (h.call(target, ev) === false) ev.preventDefault();
        } catch (e) { reportError(e); }
      }
    }
  }

  function dispatch(target, ev) {
    ev.target = target;
    const path = [];
    for (let t = target; t; t = parentTarget(t, ev)) path.push(t);
    ev._path = path;
    // Retargeting: listeners outside a shadow tree see its host as the target.
    const targets = [];
    let seen = target;
    for (let i = 0; i < path.length; i++) {
      if (i > 0 && isShadowRoot(path[i - 1])) seen = path[i];
      targets.push(seen);
    }
    for (let i = path.length - 1; i > 0 && !ev._stop; i--) { ev.target = targets[i]; invoke(path[i], ev, 1); }
    ev.target = target;
    if (!ev._stop) invoke(target, ev, 2);
    if (ev.bubbles) for (let i = 1; i < path.length && !ev._stop; i++) { ev.target = targets[i]; invoke(path[i], ev, 3); }
    ev.target = targets[targets.length - 1] || target;
    ev.currentTarget = null;
    ev.eventPhase = 0;
    ev._stop = ev._stopNow = false;
    return !ev.defaultPrevented;
  }

  // ---------------------------------------------------------------- nodes
  function insert(parent, child, ref) {
    if (child === null || child === undefined || typeof child.__oxideId !== 'number') throw new TypeError('parameter 1 is not of type \'Node\'.');
    const from = foreign(child);
    if (from ? from.isFragment(child) : fragments.has(child.__oxideId)) {
      for (const c of [...child.childNodes]) insert(parent, c, ref);
      return child;
    }
    const wrong = (why) => { throw new DOMException(why, 'HierarchyRequestError'); };
    const to = parent.nodeType, type = child.nodeType;
    if (to !== 1 && to !== 9 && to !== 11) wrong('This node type does not support this method.');
    if (ref && ref.parentNode !== parent) throw new DOMException('The node before which the new node is to be inserted is not a child of this node.', 'NotFoundError');
    if (type === 9 || (to === 9 ? type === 3 : type === 10)) wrong(`Nodes of type '${child.nodeName}' may not be inserted inside nodes of type '${parent.nodeName}'.`);
    if (from) adopt(child, from);
    if (!O.insertBefore(idOf(parent), idOf(child), ref ? idOf(ref) : -1))
      throw new DOMException('The operation would yield an incorrect node tree.', 'HierarchyRequestError');
    // (One that imports others would have to wait for them.)
    if (child instanceof H.HTMLStyleElement && child.isConnected && !/@import/i.test(child.textContent)) {
      setTimeout(() => { if (child.isConnected) dispatch(child, trusted(new Event('load'))); }, 0);
    }
    return child;
  }
  // Nodes from another same-origin window: the subtree moves into this document, where the
  // same objects go on standing for it. (Browsers leave their prototypes alone; here the
  // methods belong to a document, so they change too.)
  function adopt(node, from) {
    if (node.nodeType === 9) throw new DOMException('The operation would yield an incorrect node tree.', 'HierarchyRequestError');
    const id = from.give(node, realm);
    if (id !== null) updateImagesIn(id);
    return node;
  }
  realm.isFragment = (n) => fragments.has(n.__oxideId);
  realm.give = (node, to) => {
    const root = node.__oxideId;
    if (O.parent(root) !== null) O.remove(root);
    // Template contents travel as the template's children, as the parser leaves them.
    for (const t of [root, ...O.elementsNamed('template', root)]) {
      const f = templateContents.get(t);
      if (f === undefined) continue;
      for (let c = O.firstChild(f); c !== null; c = O.firstChild(f)) O.insertBefore(t, c, -1);
      templateContents.delete(t);
    }
    const pairs = to.take(realm.id, root);
    if (!pairs) return null;
    for (let i = 0; i < pairs.length; i += 2) {
      const [old, id] = [pairs[i], pairs[i + 1]], w = cache.get(old);
      if (svgCreated.has(old)) to.markSvg(id);
      if (!w) continue;
      cache.delete(old);
      to.receive(w, id, listeners.get(w), handlerProps.get(w));
    }
    return pairs[1];
  };
  realm.take = (from, id) => O.takeNode(from, id);
  realm.markSvg = (id) => { svgCreated.add(id); };
  realm.receive = (w, id, on, props) => {
    Object.setPrototypeOf(w, protoOf(id));
    setId(w, id);
    if (on) listeners.set(w, on);
    if (props) handlerProps.set(w, props);
  };
  // A copy of a node of another window, for this document.
  function copyForeign(node, deep, from) {
    if (from.isFragment(node)) {
      const f = document.createDocumentFragment();
      if (deep) for (const c of node.childNodes) f.appendChild(copyForeign(c, true, from));
      return f;
    }
    // Of a copy made there, so template contents and SVG come along.
    return adopt(node.cloneNode(deep), from);
  }

  // `append(…)` and friends take nodes, and anything else as text.
  const toNode = (n) => (n !== null && n !== undefined && typeof n.__oxideId === 'number' ? n : document.createTextNode(String(n)));

  class Node extends EventTarget {
    get nodeType() { return O.nodeType(this.__oxideId); }
    get nodeName() { return O.nodeName(this.__oxideId); }
    get parentNode() { return wrap(O.parent(this.__oxideId)); }
    get parentElement() { const p = this.parentNode; return p && p.nodeType === 1 ? p : null; }
    get childNodes() { return live(this, 'childNodes', NodeList, true, () => O.childNodes(this.__oxideId)); }
    get firstChild() { return wrap(O.firstChild(this.__oxideId)); }
    get lastChild() { return wrap(O.lastChild(this.__oxideId)); }
    get nextSibling() { return wrap(O.next(this.__oxideId)); }
    get previousSibling() { return wrap(O.prev(this.__oxideId)); }
    get textContent() { return O.text(this.__oxideId); }
    set textContent(v) { O.setText(this.__oxideId, v === null || v === undefined ? '' : String(v)); }
    get nodeValue() { const t = this.nodeType; return t === 3 || t === 8 ? O.text(this.__oxideId) : null; }
    set nodeValue(v) { const t = this.nodeType; if (t === 3 || t === 8) O.setText(this.__oxideId, String(v)); }
    get isConnected() { return O.isConnected(this.__oxideId); }
    get ownerDocument() { return this === document || this.nodeType === 9 ? null : nodeDocument(this.__oxideId); }
    appendChild(c) { return insert(this, c, null); }
    insertBefore(c, r) { return insert(this, c, r || null); }
    removeChild(c) {
      if (O.parent(idOf(c)) !== this.__oxideId || foreign(c)) throw new DOMException('Not a child', 'NotFoundError');
      O.remove(c.__oxideId); return c;
    }
    replaceChild(n, o) {
      if (O.parent(idOf(o)) !== this.__oxideId || foreign(o)) throw new DOMException('The node to be replaced is not a child of this node.', 'NotFoundError');
      if (n === o) return o;
      insert(this, n, o);
      O.remove(o.__oxideId);
      return o;
    }
    contains(n) {
      if (!n || foreign(n)) return false;
      for (let id = n.__oxideId; id !== null && id !== undefined; id = O.parent(id)) if (id === this.__oxideId) return true;
      return false;
    }
    hasChildNodes() { return O.firstChild(this.__oxideId) !== null; }
    cloneNode(deep) { return wrap(O.cloneNode(this.__oxideId, !!deep)); }
    getRootNode() { return this.isConnected ? document : this; }
    isSameNode(n) { return n === this; }
    isEqualNode(n) {
      if (!n || n.nodeType !== this.nodeType || n.nodeName !== this.nodeName || n.nodeValue !== this.nodeValue) return false;
      if (this.nodeType === 1) {
        const names = O.attrNames(this.__oxideId);
        if (names.length !== O.attrNames(n.__oxideId).length || names.some((a) => O.getAttr(this.__oxideId, a) !== O.getAttr(n.__oxideId, a))) return false;
      }
      const a = this.childNodes, b = n.childNodes;
      return a.length === b.length && a.every((c, i) => c.isEqualNode(b[i]));
    }
    // Merges adjacent text nodes and drops empty ones.
    normalize() {
      let text = null;
      for (const c of [...this.childNodes]) {
        if (c.nodeType !== 3) { text = null; c.normalize(); } else if (!c.data) c.remove(); else if (text) {
          const at = text.data.length;
          text.appendData(c.data);
          O.rangeMerge(c.__oxideId, text.__oxideId, at);
          c.remove();
        } else text = c;
      }
    }
    get baseURI() { return O.baseUrl(); }
    lookupNamespaceURI() { return null; }
    lookupPrefix() { return null; }
    isDefaultNamespace(ns) { return !ns; }
    compareDocumentPosition(other) {
      const a = this.__oxideId, b = idOf(other), from = foreign(other);
      if (from) return 1 | 32 | (realm.id < from.id ? 4 : 2);
      if (a === b) return 0;
      const chain = (n) => { const c = []; for (; n !== null; n = O.parent(n)) c.push(n); return c.reverse(); };
      const A = chain(a), B = chain(b);
      // Different trees: disconnected, with a consistent (arbitrary) order.
      if (A[0] !== B[0]) return 1 | 32 | (a < b ? 4 : 2);
      let i = 0;
      while (i < A.length && i < B.length && A[i] === B[i]) i++;
      if (i === A.length) return 16 | 4; // other is a descendant: contained by, following
      if (i === B.length) return 8 | 2; // other is an ancestor: contains, preceding
      for (let s = O.next(A[i]); s !== null; s = O.next(s)) if (s === B[i]) return 4;
      return 2;
    }
  }
  Object.defineProperty(Node.prototype, '__oxideRealm', { value: realm });
  for (const [k, v] of [['ELEMENT_NODE', 1], ['ATTRIBUTE_NODE', 2], ['TEXT_NODE', 3], ['CDATA_SECTION_NODE', 4], ['ENTITY_REFERENCE_NODE', 5],
    ['ENTITY_NODE', 6], ['PROCESSING_INSTRUCTION_NODE', 7], ['COMMENT_NODE', 8], ['DOCUMENT_NODE', 9], ['DOCUMENT_TYPE_NODE', 10],
    ['DOCUMENT_FRAGMENT_NODE', 11], ['NOTATION_NODE', 12], ['DOCUMENT_POSITION_DISCONNECTED', 1], ['DOCUMENT_POSITION_PRECEDING', 2],
    ['DOCUMENT_POSITION_FOLLOWING', 4], ['DOCUMENT_POSITION_CONTAINS', 8], ['DOCUMENT_POSITION_CONTAINED_BY', 16],
    ['DOCUMENT_POSITION_IMPLEMENTATION_SPECIFIC', 32]]) {
    Object.defineProperty(Node, k, { value: v, enumerable: true });
    Object.defineProperty(Node.prototype, k, { value: v, enumerable: true });
  }

  class CharacterData extends Node {
    get data() { return O.text(this.__oxideId); }
    set data(v) { O.setText(this.__oxideId, v === null ? '' : String(v)); }
    get length() { return O.text(this.__oxideId).length; }
    get nextElementSibling() { return nextElement(this.__oxideId, 1); }
    get previousElementSibling() { return nextElement(this.__oxideId, -1); }
    substringData(offset, count) {
      const d = this.data;
      if (offset > d.length) throw new DOMException('The offset is greater than the length.', 'IndexSizeError');
      return d.substr(offset, count);
    }
    appendData(s) { this.replaceData(this.data.length, 0, s); }
    insertData(offset, s) { this.replaceData(offset, 0, s); }
    deleteData(offset, count) { this.replaceData(offset, count, ''); }
    replaceData(offset, count, s) {
      const d = this.data;
      offset = Number(offset) >>> 0;
      if (offset > d.length) throw new DOMException('The offset is greater than the length.', 'IndexSizeError');
      count = Math.min(Number(count) >>> 0, d.length - offset);
      s = String(s);
      O.setText(this.__oxideId, d.slice(0, offset) + s + d.slice(offset + count), offset, count, s.length);
    }
    before(...nodes) { const p = this.parentNode; if (p) for (const n of nodes) insert(p, toNode(n), this); }
    after(...nodes) { const p = this.parentNode; if (!p) return; const nx = this.nextSibling; for (const n of nodes) insert(p, toNode(n), nx); }
    replaceWith(...nodes) { const p = this.parentNode; if (!p) return; for (const n of nodes) insert(p, toNode(n), this); this.remove(); }
    remove() { O.remove(this.__oxideId); }
  }
  class Text extends CharacterData {
    get wholeText() { return this.data; }
    splitText(offset) {
      const d = this.data;
      offset = Number(offset) >>> 0;
      if (offset > d.length) throw new DOMException('The offset is greater than the length.', 'IndexSizeError');
      const rest = document.createTextNode(d.slice(offset));
      const p = this.parentNode;
      if (p) {
        insert(p, rest, this.nextSibling);
        O.rangeSplit(this.__oxideId, rest.__oxideId, offset);
      }
      this.replaceData(offset, d.length, '');
      return rest;
    }
  }
  // Never created in an HTML document, but they're part of the platform's shape.
  class CDATASection extends Text {}
  class Comment extends CharacterData {}
  class ProcessingInstruction extends CharacterData { get target() { return ''; } }
  class DocumentType extends Node {
    get name() { return O.nodeName(this.__oxideId); }
    get publicId() { return O.doctypeId(this.__oxideId, false); }
    get systemId() { return O.doctypeId(this.__oxideId, true); }
    remove() { O.remove(this.__oxideId); }
  }

  const kebab = (p) => (p === 'cssFloat' ? 'float' : String(p).replace(/[A-Z]/g, (c) => '-' + c.toLowerCase()));
  // The style property a script's name stands for: `webkitLineClamp` is `-webkit-line-clamp`.
  const cssName = (p) => kebab(p).replace(/^webkit-/, '-webkit-');
  const camel = (p) => p.replace(/-([a-z])/g, (_, c) => c.toUpperCase());

  // Splits declarations at the semicolons outside strings, parentheses and comments.
  function splitDeclarations(s) {
    if (!/["'(\\/]/.test(s)) return s.split(';');
    const out = [];
    let start = 0, depth = 0, quote = '';
    for (let i = 0; i < s.length; i++) {
      const c = s[i];
      if (c === '\\') i++;
      else if (quote) { if (c === quote) quote = ''; } else if (c === '"' || c === "'") quote = c;
      else if (c === '/' && s[i + 1] === '*') { const e = s.indexOf('*/', i + 2); s = s.slice(0, i) + (e < 0 ? '' : s.slice(e + 2)); i--; } else if (c === '(') depth++;
      else if (c === ')') depth = Math.max(0, depth - 1);
      else if (c === ';' && !depth) { out.push(s.slice(start, i)); start = i + 1; }
    }
    out.push(s.slice(start));
    return out;
  }
  const propertyName = (k) => { k = String(k).trim(); return k.startsWith('--') ? k : k.toLowerCase(); };
  function parseStyle(s) {
    const m = new Map();
    for (const part of splitDeclarations(s || '')) {
      const i = part.indexOf(':');
      if (i > 0) { const k = propertyName(part.slice(0, i)); m.delete(k); m.set(k, part.slice(i + 1).trim()); }
    }
    return m;
  }
  const importantAt = /\s*!\s*important\s*$/i;
  const joinStyle = (m) => [...m].map(([k, v]) => k + ': ' + v + ';').join(' ');
  // A shorthand answers from its own declaration; a longhand from the shorthand that set
  // it when all its parts are the same (`margin: 0`) isn't worked out.
  class CSSStyleDeclaration {
    get cssText() { return this._text(); }
    set cssText(v) { this._write(String(v)); }
    get length() { return this._read().size; }
    item(i) { return [...this._read().keys()][i] ?? ''; }
    getPropertyValue(k) { return (this._read().get(propertyName(k)) ?? '').replace(importantAt, ''); }
    getPropertyPriority(k) { return importantAt.test(this._read().get(propertyName(k)) ?? '') ? 'important' : ''; }
    setProperty(k, v, priority) {
      const m = this._read();
      const name = propertyName(k);
      const value = v === null || v === undefined ? '' : String(v).trim();
      if (value === '') { if (!m.delete(name)) return; } else m.set(name, value + (String(priority || '').toLowerCase() === 'important' ? ' !important' : ''));
      this._write(joinStyle(m));
    }
    removeProperty(k) {
      const old = this.getPropertyValue(k);
      const m = this._read();
      if (m.delete(propertyName(k))) this._write(joinStyle(m));
      return old;
    }
    get parentRule() { return this._rule || null; }
    *[Symbol.iterator]() { yield* this._read().keys(); }
  }
  // Property access by name (`style.fontSize`, `style['font-size']`) goes through a proxy.
  const cssProperties = new Set();
  const declarationProxy = {
    get(t, prop, self) {
      if (typeof prop !== 'string' || prop in t) return Reflect.get(t, prop, t);
      if (/^\d+$/.test(prop)) return t.item(Number(prop)) || undefined;
      return t.getPropertyValue(cssName(prop));
    },
    set(t, prop, v) {
      if (prop === 'cssText') { t.cssText = v; return true; }
      if (typeof prop !== 'string' || prop in t) { Reflect.set(t, prop, v, t); return true; }
      t.setProperty(cssName(prop), v);
      return true;
    },
    has(t, prop) { return prop in t || (typeof prop === 'string' && (cssProperties.has(cssName(prop)) || cssProperties.has(kebab(prop).replace(/^-?(webkit|moz|ms)-/, '')))); },
  };
  // `read` gives the declarations' text, `write` replaces it (none: read-only).
  function declaration(read, write, rule) {
    const d = Object.create(CSSStyleDeclaration.prototype);
    Object.defineProperties(d, {
      _text: { value: read },
      _read: { value: () => parseStyle(read()) },
      _write: { value: write },
      _rule: { value: rule },
    });
    return new Proxy(d, declarationProxy);
  }
  const styleCache = new WeakMap();
  function styleOf(el) {
    let p = styleCache.get(el);
    if (!p) {
      p = declaration(
        () => O.getAttr(el.__oxideId, 'style') ?? '',
        (s) => { if (s) O.setAttr(el.__oxideId, 'style', s); else O.removeAttr(el.__oxideId, 'style'); });
      styleCache.set(el, p);
    }
    return p;
  }

  class DOMStringMap { get [Symbol.toStringTag]() { return 'DOMStringMap'; } }
  class DOMTokenList {
    get length() { return this._get().length; }
    get value() { return O.getAttr(this._el.__oxideId, this._attr) || ''; }
    set value(v) { O.setAttr(this._el.__oxideId, this._attr, String(v)); }
    _get() { const v = O.getAttr(this._el.__oxideId, this._attr); return v ? [...new Set(v.split(/\s+/).filter(Boolean))] : []; }
    _put(a) { if (a.length || O.getAttr(this._el.__oxideId, this._attr) !== null) O.setAttr(this._el.__oxideId, this._attr, a.join(' ')); }
    add(...t) { const a = this._get(); for (const x of t.map(token)) if (!a.includes(x)) a.push(x); this._put(a); }
    remove(...t) { t = t.map(token); this._put(this._get().filter((x) => !t.includes(x))); }
    toggle(t, force) {
      t = token(t);
      const has = this._get().includes(t);
      const on = force === undefined ? !has : !!force;
      if (on && !has) this.add(t); else if (!on && has) this.remove(t);
      return on;
    }
    contains(t) { return this._get().includes(String(t)); }
    replace(a, b) { const l = this._get(); const i = l.indexOf(token(a)); if (i < 0) return false; l[i] = token(b); this._put([...new Set(l)]); return true; }
    supports(t) {
      const known = supportedTokens[this._attr];
      if (!known) throw new TypeError('This DOMTokenList has no supported tokens.');
      return known.includes(String(t).toLowerCase());
    }
    item(i) { return this._get()[i] ?? null; }
    forEach(f, thisArg) { this._get().forEach((t, i) => f.call(thisArg, t, i, this)); }
    keys() { return this._get().keys(); }
    values() { return this._get().values(); }
    entries() { return this._get().entries(); }
    toString() { return this.value; }
    [Symbol.iterator]() { return this._get()[Symbol.iterator](); }
    get [Symbol.toStringTag]() { return 'DOMTokenList'; }
  }
  const supportedTokens = { rel: ['stylesheet', 'preload', 'modulepreload', 'noopener', 'noreferrer'] };
  function token(t) {
    t = String(t);
    if (t === '') throw new DOMException('The token provided must not be empty.', 'SyntaxError');
    if (/\s/.test(t)) throw new DOMException(`The token provided ('${t}') contains HTML space characters, which are not valid in tokens.`, 'InvalidCharacterError');
    return t;
  }
  const tokenLists = new WeakMap(); // element -> { attribute: list }
  function tokenList(el, attr) {
    let lists = tokenLists.get(el);
    if (!lists) tokenLists.set(el, (lists = {}));
    if (!lists[attr]) {
      const l = Object.create(DOMTokenList.prototype, { _el: { value: el }, _attr: { value: attr } });
      lists[attr] = new Proxy(l, {
        get: (t, k) => (typeof k === 'string' && /^\d+$/.test(k) ? t._get()[k] : Reflect.get(t, k, t)),
      });
    }
    return lists[attr];
  }

  class DOMRectReadOnly {
    constructor(x = 0, y = 0, width = 0, height = 0) {
      // Pages measure elements thousands of times: plain fields, not defineProperty.
      this.x = Number(x); this.y = Number(y); this.width = Number(width); this.height = Number(height);
    }
    get top() { return Math.min(this.y, this.y + this.height); }
    get left() { return Math.min(this.x, this.x + this.width); }
    get right() { return Math.max(this.x, this.x + this.width); }
    get bottom() { return Math.max(this.y, this.y + this.height); }
    toJSON() { const { x, y, width, height, top, right, bottom, left } = this; return { x, y, width, height, top, right, bottom, left }; }
    static fromRect(r = {}) { return new this(r.x, r.y, r.width, r.height); }
  }
  class DOMRect extends DOMRectReadOnly {}
  const mkRect = (x, y, w, h) => new DOMRect(x, y, w, h);
  const rect = () => new DOMRect();
  // Sizes and scrolling of elements. The root element stands for the viewport and the page.
  const clientSize = (el, axis) => {
    if (el === document.documentElement) return axis ? innerHeight : innerWidth;
    const m = O.metrics(el.__oxideId), r = m && O.rect(el.__oxideId);
    return r ? Math.max(0, Math.round(r[2 + axis] - (axis ? m[0] + m[2] : m[1] + m[3]))) : 0;
  };
  const scrollSize = (el, axis) => {
    if (el === document.documentElement) return Math.max(axis ? innerHeight : innerWidth, Math.round(O.scrollState(true)[2 + axis]));
    const m = O.metrics(el.__oxideId, true);
    return m ? Math.max(Math.round(m[4 + axis]), clientSize(el, axis)) : 0;
  };
  const offsetIn = (el, axis) => {
    const r = O.pageRect(el.__oxideId), parent = r && el.offsetParent;
    if (!parent) return r ? Math.round(r[axis]) : 0;
    if (parent === document.body) return Math.round(r[axis]);
    const p = O.pageRect(parent.__oxideId), m = O.metrics(parent.__oxideId);
    return Math.round(r[axis] - (p ? p[axis] : 0) - (m ? m[axis ? 0 : 3] : 0));
  };
  const scrollPosition = (el) => (el === document.documentElement ? O.scrollState() : O.elScroll(el.__oxideId));
  // `behavior`: "smooth", "instant", or as the element's style says.
  const scrollElement = (el, x, y, behavior) => {
    const page = el === document.documentElement;
    const how = behavior === 'smooth' ? 1 : behavior === 'instant' ? 2 : 0;
    if (page ? O.scrollTo(Number(x) || 0, Number(y) || 0, how, el.__oxideId) : O.setElScroll(el.__oxideId, Number(x) || 0, Number(y) || 0, how)) queueScroll(page ? document : el);
  };
  const scrollBehavior = (o) => {
    const b = o !== null && typeof o === 'object' ? o.behavior : undefined;
    if (b === undefined || b === 'auto' || b === 'smooth' || b === 'instant') return b;
    throw new TypeError(`Failed to scroll: The provided value '${b}' is not a valid enum value of type ScrollBehavior.`);
  };
  const scrollArguments = (x, y, rest) => (x !== null && typeof x === 'object' ? [x.left ?? rest[0], x.top ?? rest[1]] : [x ?? rest[0], y ?? rest[1]]);
  // An element's padding box, in the viewport.
  const paddingBox = (el) => {
    const r = O.rect(el.__oxideId) || [0, 0, 0, 0], m = O.metrics(el.__oxideId) || [0, 0, 0, 0];
    return mkRect(r[0] + m[3], r[1] + m[0], r[2] - m[1] - m[3], r[3] - m[0] - m[2]);
  };
  // How far to scroll a view of [v0, v1] to have [a0, a1] in it as `scrollIntoView` was told.
  const alignBy = (how, a0, a1, v0, v1) => {
    if (how === 'center') return (a0 + a1 - v0 - v1) / 2;
    if (how === 'end') return a1 - v1;
    if (how === 'nearest') {
      if (a0 >= v0 === a1 <= v1) return 0; // all of it shows, or it fills the view
      return a0 < v0 === a1 - a0 <= v1 - v0 ? a0 - v0 : a1 - v1;
    }
    return a0 - v0;
  };
  // `scroll` events come at most once a frame, `scrollend` when it has been still.
  const scrolledTargets = new Set(), scrollEnds = new Map();
  const queueScroll = (t) => {
    if (!scrolledTargets.size) setTimeout(() => { const all = [...scrolledTargets]; scrolledTargets.clear(); all.forEach(fireScroll); recheckIntersections(); }, 16);
    scrolledTargets.add(t);
  };
  const fireScroll = (t) => {
    clearTimeout(scrollEnds.get(t));
    scrollEnds.set(t, setTimeout(() => { scrollEnds.delete(t); dispatch(t, trusted(new Event('scrollend', { bubbles: t === document }))); }, 150));
    dispatch(t, trusted(new Event('scroll', { bubbles: t === document })));
  };
  // What is at a point of the viewport, topmost first, as seen from `scope` (a document or
  // shadow root): elements in other shadow trees show as their hosts.
  const elementsAt = (scope, x, y) => {
    x = Number(x); y = Number(y);
    if (!Number.isFinite(x) || !Number.isFinite(y)) throw new TypeError('The provided double value is non-finite.');
    if (x < 0 || y < 0 || x > innerWidth || y > innerHeight || (scope.nodeType === 9 && scope !== document)) return [];
    const out = new Set();
    for (const id of O.hitTest(x, y)) {
      let n = wrap(id), root = n.getRootNode();
      while (root !== scope && isShadowRoot(root)) { n = root.host; root = n.getRootNode(); }
      out.add(n);
    }
    if (scope === document && O.scrollState()[2] > 0) out.add(document.documentElement);
    return [...out];
  };

  function nextElement(id, dir) {
    for (let s = dir > 0 ? O.next(id) : O.prev(id); s !== null; s = dir > 0 ? O.next(s) : O.prev(s))
      if (O.nodeType(s) === 1) return wrap(s);
    return null;
  }

  const byTagName = (scope, t) => {
    const sel = String(t) === '*' ? '*' : CSS.escape(String(t));
    return live(scope, 'tag ' + sel, HTMLCollection, true, () => qsa(scope.__oxideId, sel, false));
  };
  // Selectors about the values of controls go by what was last found of them.
  const judge = (s) => { if (/valid|indeterminate|-range/.test(s)) global.__oxide_refreshForms(); };
  function qsa(scope, sel, first) {
    judge(sel);
    const r = O.qsa(scope, String(sel), first);
    if (r === null) throw new DOMException(`'${sel}' is not a valid selector`, 'SyntaxError');
    return r;
  }

  // Attributes as nodes: an Attr reads and writes its element's attribute (or keeps its
  // own value while detached), and `element.attributes` is a live NamedNodeMap.
  const attrNodes = new Map(); // element id -> Map(name -> Attr)
  class Attr extends Node {
    get nodeType() { return 2; }
    get nodeName() { return this.name; }
    get name() { return this._name; }
    get localName() { return this._name; }
    get namespaceURI() { return null; }
    get prefix() { return null; }
    get specified() { return true; }
    get ownerElement() { return this._el; }
    get ownerDocument() { return this._el ? this._el.ownerDocument : document; }
    get value() { return this._el ? (O.getAttr(this._el.__oxideId, this._name) ?? this._value) : this._value; }
    set value(v) { this._value = String(v); if (this._el) O.setAttr(this._el.__oxideId, this._name, this._value); }
    get nodeValue() { return this.value; }
    set nodeValue(v) { this.value = v; }
    get textContent() { return this.value; }
    set textContent(v) { this.value = v; }
    get parentNode() { return null; }
    get childNodes() { return []; }
    get firstChild() { return null; }
    get lastChild() { return null; }
    get nextSibling() { return null; }
    get previousSibling() { return null; }
    get isConnected() { return false; }
    cloneNode() { return newAttr(this._name, this.value, null); }
  }
  function newAttr(name, value, el) {
    const a = Object.create(Attr.prototype);
    a._name = name; a._value = value; a._el = el;
    return a;
  }
  function attrNode(el, name) {
    let m = attrNodes.get(el.__oxideId);
    if (!m) { m = new Map(); attrNodes.set(el.__oxideId, m); }
    let a = m.get(name);
    if (!a) { a = newAttr(name, O.getAttr(el.__oxideId, name) ?? '', el); m.set(name, a); }
    return a;
  }
  class NamedNodeMap {
    get length() { return O.attrNames(this._el.__oxideId).length; }
    item(i) { const n = O.attrNames(this._el.__oxideId)[i]; return n === undefined ? null : attrNode(this._el, n); }
    getNamedItem(name) { const n = String(name).toLowerCase(); return O.getAttr(this._el.__oxideId, n) === null ? null : attrNode(this._el, n); }
    getNamedItemNS(_, local) { return this.getNamedItem(local); }
    setNamedItem(attr) {
      const old = this.getNamedItem(attr.name);
      const oldValue = old ? old.value : null;
      O.setAttr(this._el.__oxideId, attr.name, attr.value);
      attr._el = this._el;
      let m = attrNodes.get(this._el.__oxideId);
      if (!m) { m = new Map(); attrNodes.set(this._el.__oxideId, m); }
      m.set(attr.name, attr);
      if (old && old !== attr) { old._el = null; old._value = oldValue; }
      return old === attr ? null : old;
    }
    setNamedItemNS(attr) { return this.setNamedItem(attr); }
    removeNamedItem(name) {
      const a = this.getNamedItem(name);
      if (!a) throw new DOMException(`No item with name '${name}' was found.`, 'NotFoundError');
      const v = a.value;
      O.removeAttr(this._el.__oxideId, a.name);
      a._el = null; a._value = v;
      attrNodes.get(this._el.__oxideId).delete(a.name);
      return a;
    }
    removeNamedItemNS(_, local) { return this.removeNamedItem(local); }
    *[Symbol.iterator]() { const names = O.attrNames(this._el.__oxideId); for (const n of names) yield attrNode(this._el, n); }
  }
  // Index access (`attributes[0]`) and live length through a proxy.
  const attributeMaps = new WeakMap();
  function attributesOf(el) {
    let p = attributeMaps.get(el);
    if (p) return p;
    const map = Object.create(NamedNodeMap.prototype);
    map._el = el;
    const index = (k) => (typeof k === 'string' && /^\d+$/.test(k) ? Number(k) : -1);
    p = new Proxy(map, {
      get(t, k) {
        const i = index(k);
        if (i >= 0) return t.item(i) ?? undefined;
        const v = Reflect.get(t, k, t);
        if (v !== undefined || typeof k !== 'string') return v;
        return t.getNamedItem(k) ?? undefined;
      },
      has(t, k) { const i = index(k); return i >= 0 ? i < t.length : k in t; },
      ownKeys(t) { return [...O.attrNames(t._el.__oxideId).map((_, i) => String(i)), ...Reflect.ownKeys(t)]; },
      getOwnPropertyDescriptor(t, k) {
        const i = index(k);
        if (i >= 0 && i < t.length) return { value: t.item(i), enumerable: true, configurable: true, writable: false };
        return Reflect.getOwnPropertyDescriptor(t, k);
      },
    });
    attributeMaps.set(el, p);
    return p;
  }

  class Element extends Node {
    get tagName() { return O.nodeName(this.__oxideId); }
    get localName() { return this.tagName.toLowerCase(); }
    get namespaceURI() { return 'http://www.w3.org/1999/xhtml'; }
    get id() { return O.getAttr(this.__oxideId, 'id') ?? ''; }
    set id(v) { O.setAttr(this.__oxideId, 'id', String(v)); }
    get className() { return O.getAttr(this.__oxideId, 'class') ?? ''; }
    set className(v) { O.setAttr(this.__oxideId, 'class', String(v)); }
    get prefix() { return null; }
    get classList() { return tokenList(this, 'class'); }
    set classList(v) { this.setAttribute('class', String(v)); }
    get relList() { return tokenList(this, 'rel'); }
    set relList(v) { this.setAttribute('rel', String(v)); }
    getAttribute(n) { return O.getAttr(this.__oxideId, String(n)); }
    getAttributeNS(_, n) { return this.getAttribute(n); }
    setAttribute(n, v) { O.setAttr(this.__oxideId, String(n), String(v)); }
    setAttributeNS(_, n, v) { this.setAttribute(n, v); }
    removeAttribute(n) { O.removeAttr(this.__oxideId, String(n)); }
    hasAttribute(n) { return O.getAttr(this.__oxideId, String(n)) !== null; }
    hasAttributeNS(_, n) { return this.hasAttribute(n); }
    removeAttributeNS(_, n) { this.removeAttribute(n); }
    hasAttributes() { return O.attrNames(this.__oxideId).length > 0; }
    getAttributeNames() { return O.attrNames(this.__oxideId); }
    toggleAttribute(n, force) {
      const has = this.hasAttribute(n);
      const on = force === undefined ? !has : !!force;
      if (on) this.setAttribute(n, ''); else this.removeAttribute(n);
      return on;
    }
    get attributes() { return attributesOf(this); }
    getAttributeNode(n) { return attributesOf(this).getNamedItem(n); }
    getAttributeNodeNS(_, n) { return this.getAttributeNode(n); }
    setAttributeNode(a) { return attributesOf(this).setNamedItem(a); }
    setAttributeNodeNS(a) { return this.setAttributeNode(a); }
    removeAttributeNode(a) { return attributesOf(this).removeNamedItem(a.name); }
    get children() { return live(this, 'children', HTMLCollection, true, () => O.children(this.__oxideId)); }
    get childElementCount() { return O.children(this.__oxideId).length; }
    get firstElementChild() { return wrap(O.children(this.__oxideId)[0] ?? -1); }
    get lastElementChild() { const c = O.children(this.__oxideId); return wrap(c[c.length - 1] ?? -1); }
    get nextElementSibling() { return nextElement(this.__oxideId, 1); }
    get previousElementSibling() { return nextElement(this.__oxideId, -1); }
    get innerHTML() { return O.innerHTML(this.__oxideId); }
    set innerHTML(v) { O.setInnerHTML(this.__oxideId, String(v)); }
    get outerHTML() { return O.outerHTML(this.__oxideId); }
    set outerHTML(v) {
      const p = this.parentNode; if (!p) return;
      for (const c of parseIn(p, v)) insert(p, c, this);
      this.remove();
    }
    get innerText() { return this.textContent; }
    set innerText(v) { this.textContent = v; }
    get outerText() { return this.textContent; }
    querySelector(s) { return wrap(qsa(this.__oxideId, s, true)[0] ?? -1); }
    querySelectorAll(s) { return wrapAll(qsa(this.__oxideId, s, false)); }
    matches(s) {
      judge(s);
      const r = O.matches(this.__oxideId, String(s));
      if (r === null) throw new DOMException(`'${s}' is not a valid selector`, 'SyntaxError');
      return r;
    }
    webkitMatchesSelector(s) { return this.matches(s); }
    closest(s) {
      judge(s);
      for (let e = this; e && e.nodeType === 1; e = e.parentElement) {
        const r = O.matches(e.__oxideId, String(s), this.__oxideId);
        if (r === null) throw new DOMException(`'${s}' is not a valid selector`, 'SyntaxError');
        if (r) return e;
      }
      return null;
    }
    getElementsByTagName(t) { return byTagName(this, t); }
    getElementsByTagNameNS(_, t) { return byTagName(this, t); }
    getElementsByClassName(c) {
      const sel = String(c).trim().split(/\s+/).filter(Boolean).map((x) => '.' + CSS.escape(x)).join('');
      return live(this, 'class ' + sel, HTMLCollection, false, () => (sel ? idsOf(this.querySelectorAll(sel)) : []));
    }
    append(...nodes) { for (const n of nodes) insert(this, toNode(n), null); }
    prepend(...nodes) { const f = this.firstChild; for (const n of nodes) insert(this, toNode(n), f); }
    before(...nodes) { const p = this.parentNode; if (p) for (const n of nodes) insert(p, toNode(n), this); }
    after(...nodes) { const p = this.parentNode; if (!p) return; const nx = this.nextSibling; for (const n of nodes) insert(p, toNode(n), nx); }
    replaceWith(...nodes) { const p = this.parentNode; if (!p) return; for (const n of nodes) insert(p, toNode(n), this); if (!nodes.includes(this)) this.remove(); }
    replaceChildren(...nodes) { O.setText(this.__oxideId, ''); this.append(...nodes); }
    remove() { O.remove(this.__oxideId); }
    insertAdjacentHTML(pos, html) {
      const outside = /^(beforebegin|afterend)$/i.test(pos);
      this.insertAdjacentElement(pos, null, parseIn((outside && this.parentElement) || this, html));
    }
    insertAdjacentElement(pos, el, many) {
      const nodes = many || [el];
      switch (String(pos).toLowerCase()) {
        case 'beforebegin': this.before(...nodes); break;
        case 'afterbegin': this.prepend(...nodes); break;
        case 'beforeend': this.append(...nodes); break;
        case 'afterend': this.after(...nodes); break;
      }
      return el || null;
    }
    insertAdjacentText(pos, t) { this.insertAdjacentElement(pos, document.createTextNode(t)); }
    get style() { return styleOf(this); }
    set style(v) { styleOf(this).cssText = v; }
    get dataset() {
      const el = this;
      return new Proxy(Object.create(DOMStringMap.prototype), {
        get(t, p) { if (typeof p !== 'string') return t[p]; const v = el.getAttribute('data-' + kebab(p)); return v === null ? undefined : v; },
        set(_, p, v) { el.setAttribute('data-' + kebab(String(p)), String(v)); return true; },
        deleteProperty(_, p) { el.removeAttribute('data-' + kebab(String(p))); return true; },
        has(_, p) { return el.hasAttribute('data-' + kebab(String(p))); },
        ownKeys() { return el.getAttributeNames().filter((n) => n.startsWith('data-')).map((n) => camel(n.slice(5))); },
        getOwnPropertyDescriptor(_, p) { if (typeof p !== 'string') return undefined; const v = el.getAttribute('data-' + kebab(String(p))); return v === null ? undefined : { value: v, enumerable: true, configurable: true, writable: true }; },
      });
    }
    get hidden() { return this.hasAttribute('hidden'); }
    set hidden(v) { this.toggleAttribute('hidden', !!v); }
    get value() {
      const t = this.tagName;
      if (t === 'INPUT' || t === 'TEXTAREA') {
        const ty = (this.getAttribute('type') || '').toLowerCase();
        if (t === 'INPUT' && (ty === 'checkbox' || ty === 'radio')) return this.getAttribute('value') ?? 'on';
        if (t === 'INPUT' && ty === 'file') { const f = forms.filesOf(this)[0]; return f ? 'C:\\fakepath\\' + f.name : ''; }
        return O.getValue(this.__oxideId);
      }
      if (t === 'SELECT') { const o = selectedOptions(this)[0]; return o ? o.value : ''; }
      if (t === 'OPTION') return this.getAttribute('value') ?? this.textContent.trim();
      return O.getAttr(this.__oxideId, 'value') ?? '';
    }
    set value(v) {
      const t = this.tagName;
      if (t === 'INPUT' || t === 'TEXTAREA') {
        if (t === 'INPUT' && inputType(this) === 'file') {
          if (v !== null && String(v) !== '') throw new DOMException("Failed to set the 'value' property on 'HTMLInputElement': This input element accepts a filename, which may only be programmatically set to the empty string.", 'InvalidStateError');
          forms.putFiles(this, []);
          return;
        }
        // Checkboxes, buttons and hidden fields keep their value in the attribute.
        if (t === 'INPUT' && ['checkbox', 'radio', 'hidden', 'submit', 'button', 'reset', 'image'].includes(inputType(this))) O.setAttr(this.__oxideId, 'value', String(v));
        else O.setValue(this.__oxideId, v === null ? '' : String(v));
        return;
      }
      if (t === 'SELECT') {
        let found = false;
        for (const o of this.querySelectorAll('option')) { const on = !found && o.value === String(v); found = found || on; O.setChecked(o.__oxideId, on); }
        setUnchosen(this, !found);
        return;
      }
      O.setAttr(this.__oxideId, 'value', String(v));
    }
    get selectedIndex() { const o = selectedOptions(this)[0]; return o ? this.querySelectorAll('option').indexOf(o) : -1; }
    set selectedIndex(i) {
      this.querySelectorAll('option').forEach((o, j) => O.setChecked(o.__oxideId, j === Number(i)));
      setUnchosen(this, !this.querySelectorAll('option')[Number(i)]);
    }
    // Checkedness is the control's own state; the `checked` attribute is its default.
    get checked() { return O.isChecked(this.__oxideId); }
    set checked(v) {
      if (v && inputType(this) === 'radio') for (const r of radioGroup(this)) if (r !== this && O.isChecked(r.__oxideId)) O.setChecked(r.__oxideId, false);
      O.setChecked(this.__oxideId, !!v);
    }
    get disabled() { return this.hasAttribute('disabled'); }
    set disabled(v) { this.toggleAttribute('disabled', !!v); }
    get selected() {
      const s = this.closest('select');
      return s ? selectedOptions(s).includes(this) : O.isChecked(this.__oxideId);
    }
    set selected(v) {
      const s = this.closest('select');
      if (s) setUnchosen(s, false);
      if (v && s && !s.hasAttribute('multiple')) for (const o of s.querySelectorAll('option')) if (o !== this) O.setChecked(o.__oxideId, false);
      O.setChecked(this.__oxideId, !!v);
    }
    get href() { const h = this.getAttribute('href'); return h === null ? '' : O.resolve(h); }
    set href(v) { this.setAttribute('href', String(v)); }
    get src() { const h = this.getAttribute('src'); return h === null ? '' : O.resolve(h); }
    set src(v) { this.setAttribute('src', String(v)); }
    get action() { return O.resolve(this.getAttribute('action') || location.href); } set action(v) { this.setAttribute('action', v); }
    get form() { return this.closest('form'); }
    get elements() {
      return namedCollection(HTMLFormControlsCollection, this.querySelectorAll('button, fieldset, input, object, output, select, textarea').filter((e) => inputType(e) !== 'image'));
    }
    get options() {
      const list = namedCollection(HTMLOptionsCollection, this.querySelectorAll('option'));
      Object.defineProperty(list, '_select', { value: this });
      return list;
    }
    get content() { return this; }
    click() {
      dispatchActivation(this, new MouseEvent('click', { bubbles: true, cancelable: true, button: 0, view: global }));
    }
    focus() { if (O.isFocusable(this.__oxideId) || (this.hasAttribute('tabindex') && !O.isInert(this.__oxideId))) doFocus(this, false); }
    blur() { if (O.focused() === this.__oxideId) doFocus(null, false); }
    select() { if (O.focused() !== this.__oxideId) this.focus(); if (O.focused() === this.__oxideId) O.setCaret(this.value.length, 0); }
    submit() { if (this.tagName === 'FORM') doSubmit(this, null); }
    requestSubmit(submitter) { if (this.tagName === 'FORM') submitForm(this, submitter || null); }
    reset() { if (this.tagName === 'FORM') resetForm(this); }
    get selectionStart() { return O.focused() === this.__oxideId ? O.selectionRange()[0] : this.value.length; }
    set selectionStart(v) { if (O.focused() === this.__oxideId) O.setCaret(Math.max(Number(v), this.selectionEnd), Number(v)); }
    get selectionEnd() { return O.focused() === this.__oxideId ? O.selectionRange()[1] : this.value.length; }
    set selectionEnd(v) { if (O.focused() === this.__oxideId) O.setCaret(Number(v), Math.min(this.selectionStart, Number(v))); }
    setSelectionRange(s, e) { if (O.focused() === this.__oxideId) O.setCaret(Number(e), Number(s)); }

    get defaultValue() { return this.tagName === 'TEXTAREA' ? this.textContent : (this.getAttribute('value') ?? ''); }
    set defaultValue(v) { if (this.tagName === 'TEXTAREA') this.textContent = String(v); else this.setAttribute('value', String(v)); }
    get defaultChecked() { return this.hasAttribute('checked'); }
    set defaultChecked(v) { this.toggleAttribute('checked', !!v); }
    get labels() {
      const own = this.id ? Array.from(document.querySelectorAll('label[for="' + CSS.escape(this.id) + '"]')) : [];
      const around = this.closest('label');
      if (around && !around.hasAttribute('for') && !own.includes(around)) own.push(around);
      return listOf(NodeList, own);
    }
    // Geometry comes from the browser's last layout, or one forced to answer (`geometry.rs`).
    scrollIntoView(arg) {
      const o = arg === false ? { block: 'end' } : arg && typeof arg === 'object' ? arg : {};
      // How far those inside have yet to go, which move smoothly.
      let left = 0, top = 0;
      for (const id of O.scrollers(this.__oxideId)) {
        const view = id < 0 ? mkRect(0, 0, innerWidth, innerHeight) : paddingBox(wrap(id));
        const r = this.getBoundingClientRect(), el = id < 0 ? document.documentElement : wrap(id);
        const dx = alignBy(o.inline || 'nearest', r.left - left, r.right - left, view.left, view.right);
        const dy = alignBy(o.block || 'start', r.top - top, r.bottom - top, view.top, view.bottom);
        const [x, y] = scrollPosition(el);
        if (!dx && !dy && id >= 0) continue;
        scrollElement(el, x + dx, y + dy, scrollBehavior(o));
        const now = scrollPosition(el);
        if (now[0] !== x || now[1] !== y) continue; // it is there already
        const goes = (to, i) => Math.max(0, Math.min(to, scrollSize(el, i) - clientSize(el, i))) - now[i];
        left += goes(x + dx, 0); top += goes(y + dy, 1);
      }
    }
    scrollTo(x, y) { const at = scrollPosition(this); scrollElement(this, ...scrollArguments(x, y, at), scrollBehavior(x)); }
    scroll(x, y) { this.scrollTo(x, y); }
    scrollBy(x, y) { const at = scrollPosition(this), by = scrollArguments(x, y, [0, 0]); scrollElement(this, at[0] + by[0], at[1] + by[1], scrollBehavior(x)); }
    getBoundingClientRect() { const r = O.rect(this.__oxideId); return r ? mkRect(...r) : rect(); }
    getClientRects() { const r = O.rect(this.__oxideId); return r ? [mkRect(...r)] : []; }
    get offsetWidth() { const r = O.rect(this.__oxideId); return r ? Math.round(r[2]) : 0; }
    get offsetHeight() { const r = O.rect(this.__oxideId); return r ? Math.round(r[3]) : 0; }
    get offsetParent() {
      const m = O.metrics(this.__oxideId);
      if (this === document.documentElement || this === document.body || (m ? m[7] : !O.rect(this.__oxideId))) return null;
      for (let e = this.parentElement; e; e = e.parentElement) {
        if (e === document.body) return e;
        const p = O.metrics(e.__oxideId);
        if (p && p[6]) return e;
        if (!(m && m[6]) && ['TD', 'TH', 'TABLE'].includes(e.tagName)) return e;
      }
      return null;
    }
    get offsetTop() { return offsetIn(this, 1); }
    get offsetLeft() { return offsetIn(this, 0); }
    get clientWidth() { return clientSize(this, 0); }
    get clientHeight() { return clientSize(this, 1); }
    get clientTop() { const m = O.metrics(this.__oxideId); return m ? Math.round(m[0]) : 0; }
    get clientLeft() { const m = O.metrics(this.__oxideId); return m ? Math.round(m[3]) : 0; }
    get scrollWidth() { return scrollSize(this, 0); }
    get scrollHeight() { return scrollSize(this, 1); }
    get scrollTop() { return scrollPosition(this)[1]; }
    set scrollTop(v) { scrollElement(this, scrollPosition(this)[0], v); }
    get scrollLeft() { return scrollPosition(this)[0]; }
    set scrollLeft(v) { scrollElement(this, v, scrollPosition(this)[1]); }
    attachShadow() { return this; }
    // <canvas>: a 2D context drawing into a native bitmap (no WebGL).
    getContext(kind) {
      if (this.tagName !== 'CANVAS' || String(kind) !== '2d') return null;
      if (!canvasContexts.has(this)) canvasContexts.set(this, canvas2d(this));
      return canvasContexts.get(this);
    }
    toDataURL() {
      if (this.tagName !== 'CANVAS') return 'data:,';
      if (!canvasContexts.has(this)) this.getContext('2d');
      const png = O.cvPng(this.__oxideId);
      if (png === null) throw unreadable('toDataURL');
      return png.length ? 'data:image/png;base64,' + btoa(byteString(png)) : 'data:,';
    }
    toBlob(cb, type) { const u = this.toDataURL(type); setTimeout(() => cb(u === 'data:,' ? null : new Blob([Uint8Array.from(atob(u.slice(22)), (c) => c.charCodeAt(0))], { type: 'image/png' })), 0); }
  }
  // What `el.innerHTML = html` would make inside `context`, as nodes.
  function parseIn(context, html) {
    const tmp = document.createElement(context.nodeType === 1 && context.localName !== 'html' ? context.localName : 'div');
    tmp.innerHTML = String(html);
    return tmp.localName === 'template' ? tmp.content.childNodes : tmp.childNodes;
  }

  // A select's chosen options. A drop-down shows its first enabled option when none is
  // marked, unless a script chose none.
  const setUnchosen = (select, on) => O.setFlag(select.__oxideId, 4, on);
  function selectedOptions(select) {
    const opts = select.querySelectorAll('option');
    const on = opts.filter((o) => O.isChecked(o.__oxideId));
    if (select.hasAttribute('multiple')) return on;
    if (on.length) return [on[on.length - 1]];
    if (O.flag(select.__oxideId, 4) || Number(select.getAttribute('size')) > 1) return [];
    return opts.filter((o) => !o.hasAttribute('disabled')).slice(0, 1);
  }
  function radioGroup(el) {
    const name = el.getAttribute('name');
    const root = el.form || el.getRootNode();
    return name && root.querySelectorAll ? root.querySelectorAll('input').filter((r) => inputType(r) === 'radio' && r.getAttribute('name') === name) : [el];
  }

  // Several controls of one name, as `form.elements[name]` gives them.
  class RadioNodeList extends NodeList {
    get value() { const r = this.find((e) => e.type === 'radio' && e.checked); return r ? r.value : ''; }
    set value(v) { const r = this.find((e) => e.type === 'radio' && e.value === String(v)); if (r) r.checked = true; }
    get [Symbol.toStringTag]() { return 'RadioNodeList'; }
  }
  class HTMLFormControlsCollection extends HTMLCollection {
    namedItem(name) {
      const k = String(name);
      const hits = k ? this.filter((e) => e.getAttribute('id') === k || e.getAttribute('name') === k) : [];
      return hits.length > 1 ? listOf(RadioNodeList, hits) : hits[0] || null;
    }
    get [Symbol.toStringTag]() { return 'HTMLFormControlsCollection'; }
  }
  class HTMLOptionsCollection extends HTMLCollection {
    get selectedIndex() { return this._select.selectedIndex; }
    set selectedIndex(i) { this._select.selectedIndex = i; }
    add(option, before) { this._select.add(option, before); }
    remove(i) { this._select.remove(i); }
    get [Symbol.toStringTag]() { return 'HTMLOptionsCollection'; }
  }

  // Reflected string attributes.
  for (const a of ['title', 'lang', 'dir', 'name', 'type', 'alt', 'rel', 'target', 'placeholder', 'role', 'download', 'method', 'htmlFor', 'width', 'height', 'tabIndex', 'accessKey', 'charset', 'media', 'integrity', 'crossOrigin', 'referrerPolicy', 'loading', 'async', 'defer']) {
    const attr = a === 'htmlFor' ? 'for' : a.toLowerCase();
    if (Object.getOwnPropertyDescriptor(Element.prototype, a)) continue;
    Object.defineProperty(Element.prototype, a, {
      get() { return O.getAttr(this.__oxideId, attr) ?? ''; },
      set(v) { O.setAttr(this.__oxideId, attr, String(v)); },
      configurable: true,
    });
  }
  // `crossOrigin = null` takes the attribute away; an unknown word means "anonymous".
  Object.defineProperty(Element.prototype, 'crossOrigin', {
    get() {
      const v = O.getAttr(this.__oxideId, 'crossorigin');
      return v === null || v === undefined ? null : v.toLowerCase() === 'use-credentials' ? 'use-credentials' : 'anonymous';
    },
    set(v) { if (v === null || v === undefined) this.removeAttribute('crossorigin'); else this.setAttribute('crossorigin', String(v)); },
    configurable: true,
  });
  // A canvas's width and height are numbers, 300 by 150 unless set.
  for (const k of ['width', 'height']) {
    const base = Object.getOwnPropertyDescriptor(Element.prototype, k);
    Object.defineProperty(Element.prototype, k, {
      get() {
        if (this.tagName !== 'CANVAS') return base.get.call(this);
        const v = parseInt(O.getAttr(this.__oxideId, k), 10);
        return v >= 0 ? v : k === 'width' ? 300 : 150;
      },
      set(v) {
        if (this.tagName !== 'CANVAS') { base.set.call(this, v); return; }
        O.setAttr(this.__oxideId, k, String(Math.max(0, Math.floor(Number(v)) || 0)));
      },
      configurable: true,
    });
  }
  // `el.onclick = fn` style handlers.
  const handlerTypes = ['click', 'dblclick', 'mousedown', 'mouseup', 'mouseover', 'mouseout', 'mousemove', 'mouseenter', 'mouseleave',
    'keydown', 'keyup', 'keypress', 'input', 'change', 'submit', 'focus', 'blur', 'load', 'error', 'scroll', 'scrollend', 'resize',
    'readystatechange', 'pointerdown', 'pointerup', 'pointermove', 'pointerover', 'pointerout', 'pointerenter', 'pointerleave',
    'pointercancel', 'gotpointercapture', 'lostpointercapture', 'contextmenu', 'auxclick', 'wheel', 'animationstart', 'animationend', 'animationiteration', 'transitionend', 'transitionstart',
    'transitionrun', 'transitioncancel', 'select', 'selectionchange', 'paste', 'copy', 'cut', 'drag', 'dragstart', 'dragend', 'dragover',
    'dragenter', 'dragleave', 'drop', 'reset', 'invalid', 'toggle', 'beforeinput', 'focusin', 'focusout', 'abort', 'cancel', 'close',
    'loadstart', 'progress', 'loadend', 'popstate', 'hashchange', 'pageshow', 'pagehide', 'beforeunload', 'unload', 'message',
    'messageerror', 'online', 'offline', 'storage', 'unhandledrejection', 'rejectionhandled', 'visibilitychange',
    'canplay', 'canplaythrough', 'durationchange', 'emptied', 'ended', 'loadeddata', 'loadedmetadata', 'pause', 'play', 'playing',
    'ratechange', 'seeked', 'seeking', 'stalled', 'suspend', 'timeupdate', 'volumechange', 'waiting', 'selectstart', 'slotchange',
    'formdata', 'securitypolicyviolation'];
  // No touch screen: like desktop browsers, no ontouch* handlers (pages test for them).
  for (const t of handlerTypes) {
    Object.defineProperty(EventTarget.prototype, 'on' + t, {
      get() { const m = handlerProps.get(this); return (m && m.get(t)) || null; },
      set(fn) {
        let m = handlerProps.get(this);
        if (!m) { m = new Map(); handlerProps.set(this, m); }
        m.set(t, typeof fn === 'function' ? fn : null);
        if (wheelTypes.has(t)) wheelListenersChanged(this);
      },
      configurable: true,
    });
  }

  // ---------------------------------------------------------------- element interfaces
  // Shaped like the platform's: generic members stay on Element, HTML ones live on
  // HTMLElement and per-tag ones on the specific interface (HTMLInputElement…), so
  // feature tests (`'value' in el`) and polyfills that read descriptors from a given
  // prototype (ShadyDOM, the custom-elements polyfill) see what a browser has.
  const fromElement = new Set();
  function give(proto, names) {
    for (const n of names) {
      const d = Object.getOwnPropertyDescriptor(Element.prototype, n);
      if (!d) throw new Error('prelude: Element has no member ' + n);
      Object.defineProperty(proto, n, d);
      fromElement.add(n);
    }
  }
  const attrName = (p) => ({ htmlFor: 'for', httpEquiv: 'http-equiv', acceptCharset: 'accept-charset' }[p] || p.toLowerCase());
  function reflect(proto, kind, names) {
    for (const p of names) {
      const a = attrName(p);
      const d = kind === 'bool' ? {
        get() { return O.getAttr(this.__oxideId, a) !== null; },
        set(v) { if (v) O.setAttr(this.__oxideId, a, ''); else O.removeAttr(this.__oxideId, a); },
      } : kind === 'url' ? {
        get() { const v = O.getAttr(this.__oxideId, a); return v === null ? '' : O.resolve(v); },
        set(v) { O.setAttr(this.__oxideId, a, String(v)); },
      } : kind === 'long' ? {
        get() { const v = parseInt(O.getAttr(this.__oxideId, a), 10); return Number.isFinite(v) ? v : 0; },
        set(v) { O.setAttr(this.__oxideId, a, String(Math.trunc(Number(v)) || 0)); },
      } : {
        get() { return O.getAttr(this.__oxideId, a) ?? ''; },
        set(v) { O.setAttr(this.__oxideId, a, String(v)); },
      };
      Object.defineProperty(proto, p, { ...d, configurable: true, enumerable: true });
    }
  }
  function iface(name, parent) {
    const C = function () { throw new TypeError('Illegal constructor'); };
    Object.defineProperty(C, 'name', { value: name });
    Object.setPrototypeOf(C, parent);
    C.prototype = Object.create(parent.prototype, { constructor: { value: C, writable: true, configurable: true } });
    Object.defineProperty(C.prototype, Symbol.toStringTag, { value: name, configurable: true });
    return C;
  }
  const accessor = (get, set) => ({ get, set, configurable: true, enumerable: true });
  // An `ontype` property on an interface.
  const eventHandler = (proto, type) => Object.defineProperty(proto, 'on' + type, accessor(
    function () { const m = handlerProps.get(this); return (m && m.get(type)) || null; },
    function (fn) { let m = handlerProps.get(this); if (!m) handlerProps.set(this, (m = new Map())); m.set(type, typeof fn === 'function' ? fn : null); }));

  // `HTMLElement` is also the custom-element base (see "custom elements").
  Object.setPrototypeOf(HTMLElement, Element);
  HTMLElement.prototype = Object.create(Element.prototype, { constructor: { value: HTMLElement, writable: true, configurable: true } });
  Object.defineProperty(HTMLElement.prototype, Symbol.toStringTag, { value: 'HTMLElement', configurable: true });
  give(HTMLElement.prototype, ['style', 'dataset', 'hidden', 'innerText', 'outerText', 'click', 'focus', 'blur', 'title', 'lang', 'dir',
    'accessKey', 'offsetWidth', 'offsetHeight', 'offsetParent', 'offsetTop', 'offsetLeft']);
  reflect(HTMLElement.prototype, 'str', ['nonce', 'autocapitalize', 'inputMode', 'enterKeyHint', 'popover']);
  reflect(HTMLElement.prototype, 'bool', ['autofocus', 'inert']);
  Object.defineProperties(HTMLElement.prototype, {
    tabIndex: accessor(
      function () { const v = parseInt(O.getAttr(this.__oxideId, 'tabindex'), 10); return Number.isFinite(v) ? v : O.isFocusable(this.__oxideId) ? 0 : -1; },
      function (v) { O.setAttr(this.__oxideId, 'tabindex', String(Math.trunc(Number(v)) || 0)); }),
    contentEditable: accessor(
      function () { const v = O.getAttr(this.__oxideId, 'contenteditable'); return v === null ? 'inherit' : v === '' ? 'true' : v.toLowerCase(); },
      function (v) { O.setAttr(this.__oxideId, 'contenteditable', String(v)); }),
    isContentEditable: accessor(function () {
      for (let e = this; e && e.nodeType === 1; e = e.parentElement) {
        const v = O.getAttr(e.__oxideId, 'contenteditable');
        if (v !== null) return v.toLowerCase() !== 'false';
      }
      return false;
    }),
    draggable: accessor(function () { return O.getAttr(this.__oxideId, 'draggable') === 'true'; }, function (v) { O.setAttr(this.__oxideId, 'draggable', v ? 'true' : 'false'); }),
    spellcheck: accessor(function () { return O.getAttr(this.__oxideId, 'spellcheck') !== 'false'; }, function (v) { O.setAttr(this.__oxideId, 'spellcheck', v ? 'true' : 'false'); }),
    translate: accessor(function () { return O.getAttr(this.__oxideId, 'translate') !== 'no'; }, function (v) { O.setAttr(this.__oxideId, 'translate', v ? 'yes' : 'no'); }),
  });

  const H = {};
  const htmlTags = new Map();
  const html = (name, tags, parent = HTMLElement) => { const C = iface(name, parent); H[name] = C; for (const t of tags) htmlTags.set(t, C); return C; };
  for (const [name, tags] of [
    ['HTMLHtmlElement', ['html']], ['HTMLHeadElement', ['head']], ['HTMLBodyElement', ['body']], ['HTMLTitleElement', ['title']],
    ['HTMLMetaElement', ['meta']], ['HTMLBaseElement', ['base']], ['HTMLDivElement', ['div']], ['HTMLSpanElement', ['span']],
    ['HTMLParagraphElement', ['p']], ['HTMLHeadingElement', ['h1', 'h2', 'h3', 'h4', 'h5', 'h6']], ['HTMLBRElement', ['br']],
    ['HTMLHRElement', ['hr']], ['HTMLPreElement', ['pre', 'listing', 'xmp']], ['HTMLQuoteElement', ['q', 'blockquote']],
    ['HTMLUListElement', ['ul']], ['HTMLOListElement', ['ol']], ['HTMLLIElement', ['li']], ['HTMLDListElement', ['dl']],
    ['HTMLAnchorElement', ['a']], ['HTMLAreaElement', ['area']], ['HTMLMapElement', ['map']], ['HTMLImageElement', ['img']],
    ['HTMLPictureElement', ['picture']], ['HTMLSourceElement', ['source']], ['HTMLTrackElement', ['track']],
    ['HTMLIFrameElement', ['iframe']], ['HTMLEmbedElement', ['embed']], ['HTMLObjectElement', ['object']], ['HTMLParamElement', ['param']],
    ['HTMLCanvasElement', ['canvas']], ['HTMLScriptElement', ['script']], ['HTMLStyleElement', ['style']], ['HTMLLinkElement', ['link']],
    ['HTMLTemplateElement', ['template']], ['HTMLSlotElement', ['slot']], ['HTMLFormElement', ['form']], ['HTMLInputElement', ['input']],
    ['HTMLTextAreaElement', ['textarea']], ['HTMLSelectElement', ['select']], ['HTMLOptionElement', ['option']],
    ['HTMLOptGroupElement', ['optgroup']], ['HTMLButtonElement', ['button']], ['HTMLLabelElement', ['label']],
    ['HTMLFieldSetElement', ['fieldset']], ['HTMLLegendElement', ['legend']], ['HTMLOutputElement', ['output']],
    ['HTMLProgressElement', ['progress']], ['HTMLMeterElement', ['meter']], ['HTMLDataListElement', ['datalist']],
    ['HTMLDataElement', ['data']], ['HTMLTimeElement', ['time']], ['HTMLTableElement', ['table']], ['HTMLTableCaptionElement', ['caption']],
    ['HTMLTableSectionElement', ['thead', 'tbody', 'tfoot']], ['HTMLTableRowElement', ['tr']], ['HTMLTableCellElement', ['td', 'th']],
    ['HTMLTableColElement', ['col', 'colgroup']], ['HTMLDialogElement', ['dialog']], ['HTMLDetailsElement', ['details']],
    ['HTMLMenuElement', ['menu']], ['HTMLModElement', ['ins', 'del']], ['HTMLDirectoryElement', ['dir']], ['HTMLFontElement', ['font']],
    ['HTMLFrameSetElement', ['frameset']], ['HTMLFrameElement', ['frame']], ['HTMLMarqueeElement', ['marquee']],
    ['HTMLUnknownElement', []],
  ]) html(name, tags);
  H.HTMLMediaElement = iface('HTMLMediaElement', HTMLElement);
  html('HTMLAudioElement', ['audio'], H.HTMLMediaElement);
  html('HTMLVideoElement', ['video'], H.HTMLMediaElement);
  // Elements whose interface is HTMLElement itself.
  for (const t of ['abbr', 'address', 'article', 'aside', 'b', 'bdi', 'bdo', 'cite', 'code', 'dd', 'dfn', 'dt', 'em', 'figcaption',
    'figure', 'footer', 'header', 'hgroup', 'i', 'kbd', 'main', 'mark', 'nav', 'noscript', 'rp', 'rt', 'ruby', 's', 'samp', 'search',
    'section', 'small', 'strong', 'sub', 'summary', 'sup', 'u', 'var', 'wbr', 'acronym', 'basefont', 'big', 'center', 'nobr',
    'noembed', 'noframes', 'plaintext', 'rb', 'rtc', 'strike', 'tt'])
    htmlTags.set(t, HTMLElement);

  const P = (names) => names.map((n) => H[n].prototype);
  for (const p of P(['HTMLInputElement', 'HTMLTextAreaElement', 'HTMLSelectElement', 'HTMLButtonElement', 'HTMLOutputElement',
    'HTMLFieldSetElement', 'HTMLObjectElement'])) give(p, ['form']);
  for (const p of P(['HTMLInputElement', 'HTMLTextAreaElement', 'HTMLSelectElement', 'HTMLButtonElement', 'HTMLOptionElement', 'HTMLDataElement',
    'HTMLOutputElement', 'HTMLParamElement'])) give(p, ['value']);
  for (const p of P(['HTMLInputElement', 'HTMLTextAreaElement', 'HTMLSelectElement', 'HTMLButtonElement', 'HTMLOptionElement',
    'HTMLOptGroupElement', 'HTMLFieldSetElement', 'HTMLLinkElement', 'HTMLStyleElement'])) give(p, ['disabled']);
  for (const p of P(['HTMLInputElement', 'HTMLTextAreaElement', 'HTMLSelectElement', 'HTMLButtonElement', 'HTMLOutputElement',
    'HTMLMeterElement', 'HTMLProgressElement'])) give(p, ['labels']);
  for (const p of P(['HTMLInputElement', 'HTMLTextAreaElement'])) give(p, ['select', 'selectionStart', 'selectionEnd', 'setSelectionRange', 'defaultValue', 'placeholder']);
  give(H.HTMLInputElement.prototype, ['checked', 'defaultChecked', 'alt']);
  give(H.HTMLSelectElement.prototype, ['selectedIndex', 'options']);
  give(H.HTMLDataListElement.prototype, ['options']);
  give(H.HTMLOptionElement.prototype, ['selected']);
  give(H.HTMLFormElement.prototype, ['action', 'elements', 'submit', 'requestSubmit', 'reset', 'method', 'target']);
  give(H.HTMLFieldSetElement.prototype, ['elements']);
  for (const p of P(['HTMLAnchorElement', 'HTMLAreaElement', 'HTMLLinkElement', 'HTMLBaseElement'])) give(p, ['href']);
  for (const p of P(['HTMLAnchorElement', 'HTMLAreaElement', 'HTMLBaseElement'])) give(p, ['target']);
  for (const p of P(['HTMLAnchorElement', 'HTMLAreaElement', 'HTMLLinkElement'])) give(p, ['rel', 'relList']);
  for (const p of P(['HTMLAnchorElement', 'HTMLAreaElement'])) give(p, ['download']);
  give(H.HTMLAreaElement.prototype, ['alt']);
  for (const p of P(['HTMLImageElement', 'HTMLScriptElement', 'HTMLIFrameElement', 'HTMLInputElement', 'HTMLEmbedElement',
    'HTMLSourceElement', 'HTMLTrackElement', 'HTMLMediaElement', 'HTMLFrameElement'])) give(p, ['src']);
  give(H.HTMLImageElement.prototype, ['alt', 'loading']);
  give(H.HTMLIFrameElement.prototype, ['loading']);
  for (const p of P(['HTMLImageElement', 'HTMLScriptElement', 'HTMLLinkElement', 'HTMLMediaElement'])) give(p, ['crossOrigin']);
  for (const p of P(['HTMLAnchorElement', 'HTMLAreaElement', 'HTMLImageElement', 'HTMLIFrameElement', 'HTMLLinkElement', 'HTMLScriptElement']))
    give(p, ['referrerPolicy']);
  for (const p of P(['HTMLScriptElement', 'HTMLLinkElement'])) give(p, ['integrity']);
  for (const p of P(['HTMLScriptElement', 'HTMLMetaElement'])) give(p, ['charset']);
  for (const p of P(['HTMLLinkElement', 'HTMLStyleElement', 'HTMLSourceElement', 'HTMLMetaElement'])) give(p, ['media']);
  for (const p of P(['HTMLInputElement', 'HTMLTextAreaElement', 'HTMLSelectElement', 'HTMLButtonElement', 'HTMLFormElement', 'HTMLIFrameElement',
    'HTMLImageElement', 'HTMLMetaElement', 'HTMLMapElement', 'HTMLObjectElement', 'HTMLOutputElement', 'HTMLParamElement',
    'HTMLFieldSetElement', 'HTMLEmbedElement', 'HTMLAnchorElement', 'HTMLSlotElement', 'HTMLFrameElement'])) give(p, ['name']);
  for (const p of P(['HTMLInputElement', 'HTMLButtonElement', 'HTMLScriptElement', 'HTMLLinkElement', 'HTMLStyleElement', 'HTMLSourceElement',
    'HTMLOListElement', 'HTMLEmbedElement', 'HTMLObjectElement', 'HTMLAnchorElement'])) give(p, ['type']);
  for (const p of P(['HTMLLabelElement', 'HTMLOutputElement'])) give(p, ['htmlFor']);
  for (const p of P(['HTMLCanvasElement', 'HTMLImageElement', 'HTMLIFrameElement', 'HTMLVideoElement', 'HTMLEmbedElement', 'HTMLObjectElement',
    'HTMLInputElement', 'HTMLSourceElement'])) give(p, ['width', 'height']);
  give(H.HTMLCanvasElement.prototype, ['getContext', 'toDataURL', 'toBlob']);
  reflect(H.HTMLScriptElement.prototype, 'bool', ['async', 'defer', 'noModule']);
  reflect(H.HTMLScriptElement.prototype, 'str', ['event']);
  const textAlias = accessor(function () { return this.textContent; }, function (v) { this.textContent = v; });
  Object.defineProperty(H.HTMLScriptElement.prototype, 'text', textAlias);
  Object.defineProperty(H.HTMLTitleElement.prototype, 'text', textAlias);
  H.HTMLScriptElement.supports = (t) => t === 'classic' || t === 'module' || t === 'importmap';
  reflect(H.HTMLMetaElement.prototype, 'str', ['content', 'httpEquiv']);
  reflect(H.HTMLLinkElement.prototype, 'str', ['as', 'hreflang', 'sizes', 'imageSrcset', 'imageSizes', 'fetchPriority']);
  reflect(H.HTMLImageElement.prototype, 'str', ['srcset', 'sizes', 'decoding', 'useMap', 'fetchPriority']);
  reflect(H.HTMLImageElement.prototype, 'bool', ['isMap']);
  reflect(H.HTMLSourceElement.prototype, 'str', ['srcset', 'sizes']);
  reflect(H.HTMLIFrameElement.prototype, 'str', ['srcdoc', 'allow', 'sandbox']);
  reflect(H.HTMLIFrameElement.prototype, 'bool', ['allowFullscreen']);
  reflect(H.HTMLAnchorElement.prototype, 'str', ['hreflang', 'ping']);
  reflect(H.HTMLFormElement.prototype, 'str', ['enctype', 'acceptCharset', 'autocomplete']);
  reflect(H.HTMLFormElement.prototype, 'bool', ['noValidate']);
  for (const p of P(['HTMLInputElement', 'HTMLTextAreaElement', 'HTMLSelectElement'])) {
    reflect(p, 'bool', ['required']);
    reflect(p, 'str', ['autocomplete']);
  }
  for (const p of P(['HTMLInputElement', 'HTMLTextAreaElement'])) {
    reflect(p, 'bool', ['readOnly']);
    for (const k of ['maxLength', 'minLength'])
      Object.defineProperty(p, k, accessor(
        function () { const v = parseInt(O.getAttr(this.__oxideId, k.toLowerCase()), 10); return v >= 0 ? v : -1; },
        function (v) { O.setAttr(this.__oxideId, k.toLowerCase(), String(Math.trunc(Number(v)) || 0)); }));
  }
  // Whether a control's value passes its constraints, and the messages for it.
  const validityFlags = ['valueMissing', 'typeMismatch', 'patternMismatch', 'tooLong', 'tooShort', 'rangeUnderflow', 'rangeOverflow', 'stepMismatch', 'badInput', 'customError'];
  class ValidityState { get valid() { return !validityFlags.some((f) => this[f]); } }
  const customValidity = new WeakMap();
  function validityOf(el) {
    const v = Object.create(ValidityState.prototype);
    for (const f of validityFlags) v[f] = false;
    v.customError = !!customValidity.get(el);
    const ty = el.tagName === 'INPUT' ? inputType(el) : '';
    const value = el.value;
    if (el.hasAttribute('required'))
      v.valueMissing = ty === 'checkbox' ? !el.checked : ty === 'radio' ? !radioGroup(el).some((r) => r.checked) : value === '';
    if (value !== '' && el.tagName === 'INPUT') {
      if (ty === 'email') v.typeMismatch = !/^[a-zA-Z0-9.!#$%&'*+/=?^_`{|}~-]+@[a-zA-Z0-9-]+(\.[a-zA-Z0-9-]+)*$/.test(value);
      if (ty === 'url') v.typeMismatch = !URL.canParse(value);
      const pattern = el.getAttribute('pattern');
      if (pattern && ['text', 'search', 'url', 'tel', 'email', 'password'].includes(ty)) {
        try { v.patternMismatch = !new RegExp('^(?:' + pattern + ')$', 'v').test(value); } catch (_) {}
      }
      if (ty === 'number' || ty === 'range') {
        const n = Number(value), min = el.getAttribute('min'), max = el.getAttribute('max');
        v.badInput = Number.isNaN(n);
        v.rangeUnderflow = !!min && n < Number(min);
        v.rangeOverflow = !!max && n > Number(max);
        const by = el.getAttribute('step') || '1', from = Number(min || el.getAttribute('value') || 0) || 0;
        if (ty === 'number' && by.toLowerCase() !== 'any') {
          const step = Number(by) > 0 ? Number(by) : 1, steps = (n - from) / step;
          v.stepMismatch = Math.abs(steps - Math.round(steps)) > 1e-7 * Math.max(1, Math.abs(steps));
        }
      }
    }
    if (['date', 'time', 'month', 'week', 'datetime-local'].includes(ty)) {
      const min = el.getAttribute('min'), max = el.getAttribute('max');
      v.badInput = value === '' && O.hasText(el.__oxideId);
      v.rangeUnderflow = value !== '' && !!min && value < min;
      v.rangeOverflow = value !== '' && !!max && value > max;
    }
    if (value !== '' && O.valueEdited(el.__oxideId)) {
      v.tooLong = el.maxLength >= 0 && value.length > el.maxLength;
      v.tooShort = el.minLength > 0 && value.length < el.minLength;
    }
    return v;
  }
  function willValidate(el) {
    if (el.hasAttribute('readonly') || O.matches(el.__oxideId, ':disabled') || el.closest('datalist')) return false;
    if (el.tagName === 'INPUT') return !['hidden', 'button', 'reset'].includes(inputType(el));
    return el.tagName === 'BUTTON' ? el.type === 'submit' : el.tagName === 'SELECT' || el.tagName === 'TEXTAREA';
  }
  function checkValidity(el) {
    if (!willValidate(el) || validityOf(el).valid) return true;
    dispatch(el, trusted(new Event('invalid', { cancelable: true })));
    return false;
  }
  const validationMessage = (el) => {
    const v = validityOf(el);
    if (!willValidate(el) || v.valid) return '';
    return customValidity.get(el) || (v.valueMissing ? 'Please fill out this field.' : v.typeMismatch ? `Please enter a valid ${inputType(el)}.`
      : v.patternMismatch ? 'Please match the requested format.' : 'Please enter a valid value.');
  };
  const reportValidity = (el) => {
    if (checkValidity(el)) return true;
    if (el.focus) el.focus();
    return false;
  };
  for (const p of P(['HTMLInputElement', 'HTMLTextAreaElement', 'HTMLSelectElement', 'HTMLButtonElement', 'HTMLFieldSetElement', 'HTMLOutputElement'])) {
    Object.defineProperties(p, {
      validity: accessor(function () { return validityOf(this); }),
      willValidate: accessor(function () { return willValidate(this); }),
      validationMessage: accessor(function () { return validationMessage(this); }),
    });
    Object.assign(p, {
      setCustomValidity(m) { customValidity.set(this, String(m)); forms.setCustom(this, String(m) !== ''); },
      checkValidity() { return checkValidity(this); },
      reportValidity() { return reportValidity(this); },
    });
  }
  Object.assign(H.HTMLFormElement.prototype, {
    checkValidity() { return this.elements.filter((e) => !checkValidity(e)).length === 0; },
    reportValidity() {
      const bad = this.elements.filter((e) => !checkValidity(e));
      if (bad.length) bad[0].focus();
      return !bad.length;
    },
  });
  Object.defineProperty(H.HTMLFormElement.prototype, 'length', accessor(function () { return this.elements.length; }));
  Object.defineProperty(H.HTMLSelectElement.prototype, 'selectedOptions', accessor(function () { return listOf(HTMLCollection, selectedOptions(this)); }));
  Object.assign(H.HTMLSelectElement.prototype, {
    item(i) { return this.options[i] ?? null; },
    namedItem(k) { return this.options.namedItem(k); },
    add(option, before) {
      const at = typeof before === 'number' ? this.options[before] : before;
      if (at) at.parentNode.insertBefore(option, at); else this.appendChild(option);
    },
    remove(i) { if (arguments.length) { const o = this.options[i]; if (o) O.remove(o.__oxideId); } else O.remove(this.__oxideId); },
  });
  reflect(H.HTMLInputElement.prototype, 'bool', ['multiple']);
  reflect(H.HTMLInputElement.prototype, 'str', ['accept', 'min', 'max', 'step', 'pattern']);
  reflect(H.HTMLSelectElement.prototype, 'bool', ['multiple']);
  reflect(H.HTMLTextAreaElement.prototype, 'long', ['rows', 'cols']);
  Object.defineProperties(H.HTMLOptionElement.prototype, {
    label: accessor(function () { return O.getAttr(this.__oxideId, 'label') ?? this.text; }, function (v) { O.setAttr(this.__oxideId, 'label', String(v)); }),
    defaultSelected: accessor(
      function () { return O.getAttr(this.__oxideId, 'selected') !== null; },
      function (v) { if (v) O.setAttr(this.__oxideId, 'selected', ''); else O.removeAttr(this.__oxideId, 'selected'); }),
  });
  reflect(H.HTMLOptGroupElement.prototype, 'str', ['label']);
  reflect(H.HTMLTableCellElement.prototype, 'str', ['headers', 'scope', 'abbr']);
  reflect(H.HTMLTableCellElement.prototype, 'long', ['colSpan', 'rowSpan']);
  reflect(H.HTMLOListElement.prototype, 'bool', ['reversed']);
  reflect(H.HTMLOListElement.prototype, 'long', ['start']);
  for (const p of P(['HTMLDetailsElement', 'HTMLDialogElement'])) reflect(p, 'bool', ['open']);
  reflect(H.HTMLDialogElement.prototype, 'bool', ['open']);
  reflect(H.HTMLTimeElement.prototype, 'str', ['dateTime']);
  reflect(H.HTMLMediaElement.prototype, 'bool', ['autoplay', 'loop', 'controls']);
  reflect(H.HTMLMediaElement.prototype, 'str', ['preload']);
  reflect(H.HTMLVideoElement.prototype, 'url', ['poster']);
  reflect(H.HTMLVideoElement.prototype, 'bool', ['playsInline']);
  reflect(H.HTMLTrackElement.prototype, 'str', ['kind', 'srclang', 'label']);
  reflect(H.HTMLButtonElement.prototype, 'bool', ['formNoValidate']);
  Object.defineProperty(H.HTMLInputElement.prototype, 'type', accessor(
    function () { return (O.getAttr(this.__oxideId, 'type') || 'text').toLowerCase(); },
    function (v) { O.setAttr(this.__oxideId, 'type', String(v)); }));
  Object.defineProperty(H.HTMLButtonElement.prototype, 'type', accessor(
    function () { const t = (O.getAttr(this.__oxideId, 'type') || '').toLowerCase(); return t === 'button' || t === 'reset' ? t : 'submit'; },
    function (v) { O.setAttr(this.__oxideId, 'type', String(v)); }));
  Object.defineProperty(H.HTMLSelectElement.prototype, 'type', accessor(function () { return this.multiple ? 'select-multiple' : 'select-one'; }));
  Object.defineProperty(H.HTMLTextAreaElement.prototype, 'type', accessor(function () { return 'textarea'; }));
  Object.defineProperty(H.HTMLSelectElement.prototype, 'length', accessor(function () { return this.options.length; }));
  Object.defineProperty(H.HTMLOptionElement.prototype, 'text', accessor(
    function () { return this.textContent.replace(/\s+/g, ' ').trim(); }, function (v) { this.textContent = v; }));
  Object.defineProperty(H.HTMLOptionElement.prototype, 'index', accessor(function () {
    const s = this.closest('select');
    return s ? Array.prototype.indexOf.call(s.options, this) : 0;
  }));
  Object.defineProperty(H.HTMLLabelElement.prototype, 'control', accessor(function () {
    const f = this.htmlFor;
    return f ? document.getElementById(f) : this.querySelector('input, select, textarea, button');
  }));
  Object.defineProperty(H.HTMLLabelElement.prototype, 'form', accessor(function () { const c = this.control; return c ? c.form : null; }));
  // URL decomposition (HTMLHyperlinkElementUtils) for <a> and <area>.
  for (const p of P(['HTMLAnchorElement', 'HTMLAreaElement'])) {
    for (const k of ['protocol', 'host', 'hostname', 'port', 'pathname', 'search', 'hash', 'origin', 'username', 'password']) {
      Object.defineProperty(p, k, accessor(
        function () { const h = this.href; if (!h) return ''; try { return new URL(h)[k]; } catch (_) { return ''; } },
        k === 'origin' ? undefined : function (v) { try { const u = new URL(this.href); u[k] = v; this.href = u.href; } catch (_) {} }));
    }
    p.toString = function () { return this.href; };
  }
  // <img>: numeric size (the rendered size once laid out, else the attribute).
  for (const k of ['width', 'height']) {
    Object.defineProperty(H.HTMLImageElement.prototype, k, accessor(
      function () { const r = O.rect(this.__oxideId); if (r) return Math.round(r[k === 'width' ? 2 : 3]); const v = parseInt(O.getAttr(this.__oxideId, k), 10); return v >= 0 ? v : (k === 'width' ? this.naturalWidth : this.naturalHeight) || 0; },
      function (v) { O.setAttr(this.__oxideId, k, String(Math.max(0, Math.trunc(Number(v)) || 0))); }));
  }
  // Image loading. The browser fetches images; an <img> asks for the one it shows when that
  // changes (its src or srcset is set, a <source> beside it or the window changes, or it's
  // created with one by the parser, innerHTML or a clone). `O.imgSource` chooses, as the
  // browser does: a key, which also says how it is fetched, the address and the density. An <img>
  // asks once and gets `load` or `error` when the answer comes.
  // Elements in documents without a browsing context (template contents) load nothing.
  const imageResults = new Map(); // key -> [width, height] | null (failed)
  const imageWaiting = new Map(); // key -> Set(img)
  const imageRequested = new Set();
  const imgStates = new WeakMap(); // img -> { key, url, density, done, waiters }
  function settleImage(img, key) {
    const st = imgStates.get(img);
    if (!st || st.key !== key || st.done) return;
    st.done = true;
    const ok = imageResults.get(key) !== null;
    for (const w of st.waiters.splice(0)) w(ok);
    dispatch(img, trusted(new Event(ok ? 'load' : 'error')));
  }
  function updateImage(img) {
    const [key, url, density] = O.imgSource(img.__oxideId) || [null, null, 1];
    const prev = imgStates.get(img);
    // An address that leads nowhere (or an empty one) is an error, no address isn't.
    const here = nodeDocument(img.__oxideId) === document;
    const bad = key || !here ? null : O.getAttr(img.__oxideId, 'src');
    if (prev && prev.key === key && prev.bad === bad) { prev.density = density; return; }
    if (prev && prev.key) { const w = imageWaiting.get(prev.key); if (w) w.delete(img); }
    // (One in such a document asks when it comes into this one.)
    const inert = key && !here;
    const st = { key: inert ? null : key, url, density, bad, done: !key, waiters: prev ? prev.waiters : [] };
    imgStates.set(img, st);
    if (!key) {
      for (const w of st.waiters.splice(0)) w(false);
      if (bad !== null) {
        setTimeout(() => { if (imgStates.get(img) === st) dispatch(img, trusted(new Event('error'))); }, 0);
      }
      return;
    }
    if (inert) return;
    if (imageResults.has(key)) { setTimeout(() => settleImage(img, key), 0); return; }
    let w = imageWaiting.get(key);
    if (!w) imageWaiting.set(key, (w = new Set()));
    w.add(img);
    if (!imageRequested.has(key)) {
      imageRequested.add(key);
      if (!O.loadImage(key, String(O.getAttr(img.__oxideId, 'loading')).toLowerCase() === 'lazy')) setTimeout(() => global.__oxide_imageLoaded(key, false), 0);
    }
  }
  const updateImagesIn = (root) => {
    if (root === null || root === undefined || nodeDocument(root) !== document) return;
    if (O.nodeName(root) === 'IMG') updateImage(wrap(root));
    for (const id of O.elementsNamed('img', root)) updateImage(wrap(id));
  };
  // The window is another size or density: those with a choice may take another picture.
  const updateChoices = () => {
    for (const id of O.elementsNamed('img', 0)) {
      if (O.getAttr(id, 'srcset') !== null || O.nodeName(O.parent(id)) === 'PICTURE') updateImage(wrap(id));
    }
  };
  global.__oxide_imageLoaded = (key, ok, w, h) => {
    imageResults.set(key, ok ? [w, h] : null);
    const waiting = imageWaiting.get(key);
    imageWaiting.delete(key);
    if (waiting) for (const img of waiting) settleImage(img, key);
  };
  {
    const setAttr = O.setAttr, removeAttr = O.removeAttr, setInnerHTML = O.setInnerHTML, cloneNode = O.cloneNode;
    const insertBefore = O.insertBefore, remove = O.remove;
    const ofImages = new Set(['src', 'srcset', 'sizes', 'crossorigin', 'media', 'type']);
    const attrChanged = (id, name) => {
      if (!ofImages.has(String(name).toLowerCase())) return;
      const el = O.nodeName(id);
      if (el === 'IMG') updateImage(wrap(id));
      else if (el === 'SOURCE') pictureChanged(O.parent(id));
    };
    const pictureChanged = (id) => { if (id !== null && O.nodeName(id) === 'PICTURE') updateImagesIn(id); };
    O.setAttr = function (id, name, value) { const r = setAttr.call(O, id, name, value); attrChanged(id, name); return r; };
    O.removeAttr = function (id, name) { const r = removeAttr.call(O, id, name); attrChanged(id, name); return r; };
    O.insertBefore = function (parent, child, ref) {
      const name = O.nodeName(child);
      const was = name === 'SOURCE' || name === 'IMG' ? O.parent(child) : null;
      const inert = otherDocuments.size > 0 && nodeDocument(child) !== document;
      const r = insertBefore.call(O, parent, child, ref);
      if (inert) updateImagesIn(child);
      pictureChanged(parent);
      if (was !== null && was !== parent && O.nodeName(was) === 'PICTURE') {
        pictureChanged(was);
        if (name === 'IMG') updateImage(wrap(child));
      }
      return r;
    };
    O.remove = function (id) {
      const was = O.parent(id), img = O.nodeName(id) === 'IMG';
      const r = remove.call(O, id);
      pictureChanged(was);
      if (img && was !== null && O.nodeName(was) === 'PICTURE') updateImage(wrap(id));
      return r;
    };
    O.setInnerHTML = function (id, html) { const r = setInnerHTML.call(O, id, html); updateImagesIn(id); return r; };
    O.cloneNode = function (id, deep) { const c = cloneNode.call(O, id, deep); if (deep) updateImagesIn(c); else if (O.nodeName(c) === 'IMG') updateImage(wrap(c)); return c; };
  }
  const imageResult = (img) => { const st = imgStates.get(img); return st && st.done && st.key ? imageResults.get(st.key) : undefined; };
  // Its own size in CSS px.
  const naturalSize = (img, i) => { const r = imageResult(img); return r ? Math.max(1, Math.round(r[i] / imgStates.get(img).density)) : 0; };
  Object.defineProperties(H.HTMLImageElement.prototype, {
    complete: accessor(function () { const st = imgStates.get(this); return !st || st.done; }),
    currentSrc: accessor(function () { const st = imgStates.get(this); return (st && st.url) || ''; }),
    naturalWidth: accessor(function () { return naturalSize(this, 0); }),
    naturalHeight: accessor(function () { return naturalSize(this, 1); }),
  });
  H.HTMLImageElement.prototype.decode = function () {
    const st = imgStates.get(this);
    const settled = (ok) => (ok ? Promise.resolve() : Promise.reject(new DOMException('The source image cannot be decoded.', 'EncodingError')));
    if (!st || st.done) return settled(!!imageResult(this));
    return new Promise((resolve, reject) => st.waiters.push((ok) => (ok ? resolve() : reject(new DOMException('The source image cannot be decoded.', 'EncodingError')))));
  };
  // ---------------------------------------------------------------- media
  // HTMLMediaElement, MediaSource and SourceBuffer. State lives here; demuxing, decoding
  // and the clock live in the renderer's media engine and the browser (HANDOFF §6f),
  // reached with `O.mediaCmd` and answered through `__oxide_mediaEvent`.
  class TimeRanges {
    constructor(r) { Object.defineProperty(this, '_r', { value: (r || []).map(([s, e]) => [s, e]) }); }
    get length() { return this._r.length; }
    start(i) { if (!(i >= 0 && i < this._r.length)) throw new DOMException('Index out of range', 'IndexSizeError'); return this._r[i][0]; }
    end(i) { if (!(i >= 0 && i < this._r.length)) throw new DOMException('Index out of range', 'IndexSizeError'); return this._r[i][1]; }
  }
  class MediaError {
    constructor(code, message) { this.code = code; this.message = message || ''; }
  }
  Object.assign(MediaError, { MEDIA_ERR_ABORTED: 1, MEDIA_ERR_NETWORK: 2, MEDIA_ERR_DECODE: 3, MEDIA_ERR_SRC_NOT_SUPPORTED: 4 });
  Object.assign(MediaError.prototype, { MEDIA_ERR_ABORTED: 1, MEDIA_ERR_NETWORK: 2, MEDIA_ERR_DECODE: 3, MEDIA_ERR_SRC_NOT_SUPPORTED: 4 });

  const mediaStates = new WeakMap(); // element -> state
  const mediaPlayers = new Map();    // player id -> element
  let nextPlayer = 0;
  const fireMedia = (el, type) => dispatch(el, trusted(new Event(type)));
  function mediaState(el) {
    let s = mediaStates.get(el);
    if (!s) {
      s = {
        player: 0, source: null, ready: 0, network: 0, paused: true, seeking: false, ended: false,
        time: 0, timeAt: 0, clockRunning: false, duration: NaN, volume: 1, muted: null, rate: 1, defaultRate: 1,
        buffered: [], error: null, width: 0, height: 0, lastTimeupdate: 0, playPromises: [], frames: 0, seekTarget: 0,
        currentSrc: '', candidates: [], activeSource: null,
      };
      mediaStates.set(el, s);
    }
    return s;
  }
  const mediaNow = () => O.now() / 1000;
  function mediaTime(s) {
    if (s.seeking) return s.seekTarget;
    let t = s.time;
    if (s.clockRunning && !s.paused) t += (mediaNow() - s.timeAt) * s.rate;
    if (Number.isFinite(s.duration)) t = Math.min(t, s.duration);
    return Math.max(0, t);
  }
  function settlePlay(s, ok, err) {
    const ps = s.playPromises;
    s.playPromises = [];
    for (const p of ps) ok ? p.resolve() : p.reject(err);
  }
  // Playback runs: `playing`, then the promises. They're taken before the event, so a
  // handler that loads something else (YouTube's does) can't turn them into rejections.
  function notifyPlaying(el, s) {
    const ps = s.playPromises;
    s.playPromises = [];
    fireMedia(el, 'playing');
    for (const p of ps) p.resolve();
  }
  // Ready state transitions and the events the spec ties to them. A handler may load
  // something else: the rest belongs to the old resource, then.
  function setReady(el, s, ready) {
    const old = s.ready;
    if (ready === old) return;
    s.ready = ready;
    const { player } = s;
    const current = () => s.ready === ready && s.player === player;
    if (old < 1 && ready >= 1) {
      if (s.source && Number.isNaN(s.duration) && Number.isFinite(s.source._duration)) s.duration = s.source._duration;
      fireMedia(el, 'durationchange');
      if (current()) fireMedia(el, 'loadedmetadata');
    }
    if (old < 2 && ready >= 2 && current()) fireMedia(el, 'loadeddata');
    if (old < 3 && ready >= 3 && current()) {
      fireMedia(el, 'canplay');
      if (!s.paused && current()) notifyPlaying(el, s);
    }
    if (old < 4 && ready >= 4 && current()) fireMedia(el, 'canplaythrough');
    if (old >= 3 && ready < 3 && !s.paused && !s.ended) fireMedia(el, 'waiting');
  }
  function timeupdate(el, s, force) {
    const now = mediaNow();
    if (!force && now - s.lastTimeupdate < 0.25) return;
    s.lastTimeupdate = now;
    fireMedia(el, 'timeupdate');
  }
  // Until the user does something in the page, sound may be off by their wish.
  const mediaVolume = (el, s) => {
    const off = O.wants()[0] === 'muted';
    if (off || s.hushed || s.muted !== null || s.volume !== 1 || el.hasAttribute('muted')) O.mediaCmd('volume', s.player, s.volume, el.muted || off);
    s.hushed = off;
  };
  function detachMedia(el, s) {
    if (s.player) { O.mediaCmd('detach', s.player); mediaPlayers.delete(s.player); s.player = 0; }
    if (s.source) { s.source._detach(); s.source = null; }
  }
  function attachProgressive(el, s, url) {
    let resolved;
    try { resolved = new URL(url, document.baseURI).href; } catch (e) { return false; }
    s.player = ++nextPlayer;
    mediaPlayers.set(s.player, el);
    s.currentSrc = resolved;
    O.mediaCmd('attachUrl', s.player, el.__oxideId, resolved);
    mediaVolume(el, s);
    if (s.rate !== 1) O.mediaCmd('rate', s.player, s.rate);
    if (!s.paused) O.mediaCmd('play', s.player);
    return true;
  }
  function failNoSource(el, s, msg) {
    s.error = new MediaError(4, msg || 'MEDIA_ELEMENT_ERROR: Format error');
    s.network = 3;
    fireMedia(el, 'error');
    settlePlay(s, false, new DOMException('The element has no supported sources.', 'NotSupportedError'));
  }
  function tryNextCandidate(el, s) {
    while (s.candidates.length) {
      const next = s.candidates.shift();
      s.activeSource = next.el;
      if (attachProgressive(el, s, next.url)) return true;
      if (next.el) dispatch(next.el, trusted(new Event('error')));
    }
    s.activeSource = null;
    return false;
  }
  // The media element load algorithm (resource selection: `src`, else the `<source>`
  // children whose type can play).
  function loadMedia(el) {
    const s = mediaState(el);
    settlePlay(s, false, new DOMException('The play() request was interrupted by a new load request.', 'AbortError'));
    const hadResource = s.network !== 0;
    detachMedia(el, s);
    if (hadResource) {
      fireMedia(el, 'emptied');
      s.ready = 0; s.paused = true; s.seeking = false; s.ended = false; s.time = 0; s.clockRunning = false;
      s.duration = NaN; s.buffered = []; s.width = 0; s.height = 0;
      if (s.wasTime) fireMedia(el, 'timeupdate');
    }
    s.error = null;
    s.currentSrc = '';
    s.candidates = [];
    s.activeSource = null;
    const srcAttr = el.getAttribute('src');
    let hasSourceChild = false;
    if (srcAttr === null && !s.srcObject) {
      for (const c of el.children) {
        if (c.localName !== 'source' || c.getAttribute('src') === null) continue;
        hasSourceChild = true;
        const ty = c.getAttribute('type');
        if (ty && !O.mediaCanPlay(ty)) continue;
        s.candidates.push({ el: c, url: c.getAttribute('src') });
      }
    }
    if (srcAttr === null && !s.srcObject && !hasSourceChild) { s.network = 0; return; }
    s.network = 2;
    setTimeout(() => fireMedia(el, 'loadstart'), 0);
    const url = srcAttr !== null ? srcAttr : (s.candidates[0] ? s.candidates[0].url : null);
    let ms = s.srcObject instanceof MediaSource ? s.srcObject : (url !== null ? blobStore.get(url) : null);
    if (!ms && url !== null) { try { ms = blobStore.get(new URL(url, document.baseURI).href); } catch (e) { /* not a URL */ } }
    if (ms instanceof MediaSource && ms.readyState === 'closed') {
      s.player = ++nextPlayer;
      mediaPlayers.set(s.player, el);
      s.source = ms;
      s.currentSrc = url || '';
      ms._attach(el, s.player);
      return;
    }
    if (srcAttr !== null) {
      if (srcAttr && attachProgressive(el, s, srcAttr)) return;
    } else if (tryNextCandidate(el, s)) {
      return;
    }
    setTimeout(() => {
      if (s.player || s.network !== 2) return;
      failNoSource(el, s);
    }, 0);
  }
  function seekMedia(el, t) {
    const s = mediaState(el);
    t = Number(t);
    if (!Number.isFinite(t)) throw new TypeError('The provided double value is non-finite.');
    if (s.ready === 0) { s.time = Math.max(0, t); return; }
    if (Number.isFinite(s.duration)) t = Math.min(t, s.duration);
    t = Math.max(0, t);
    s.seeking = true; s.seekTarget = t; s.ended = false; s.time = t; s.timeAt = mediaNow(); s.clockRunning = false;
    fireMedia(el, 'seeking');
    if (s.player) O.mediaCmd('seek', s.player, t);
  }
  const mediaProto = H.HTMLMediaElement.prototype;
  Object.defineProperties(mediaProto, {
    src: accessor(function () { const v = this.getAttribute('src'); return v === null ? '' : new URL(v, document.baseURI).href; },
      function (v) { this.setAttribute('src', String(v)); loadMedia(this); }),
    srcObject: accessor(function () { return mediaState(this).srcObject || null; },
      function (v) { mediaState(this).srcObject = v || null; loadMedia(this); }),
    currentSrc: accessor(function () { const s = mediaState(this); return s.network ? (s.currentSrc || this.src) : ''; }),
    paused: accessor(function () { return mediaState(this).paused; }),
    ended: accessor(function () { return mediaState(this).ended; }),
    seeking: accessor(function () { return mediaState(this).seeking; }),
    readyState: accessor(function () { return mediaState(this).ready; }),
    networkState: accessor(function () { return mediaState(this).network; }),
    error: accessor(function () { return mediaState(this).error; }),
    duration: accessor(function () { return mediaState(this).duration; }),
    currentTime: accessor(function () { return mediaTime(mediaState(this)); }, function (t) { seekMedia(this, t); }),
    buffered: accessor(function () { return new TimeRanges(mediaState(this).buffered); }),
    seekable: accessor(function () { const d = mediaState(this).duration; return new TimeRanges(d > 0 ? [[0, Number.isFinite(d) ? d : 0]] : []); }),
    played: accessor(function () { const t = mediaTime(mediaState(this)); return new TimeRanges(t > 0 ? [[0, t]] : []); }),
    volume: accessor(function () { return mediaState(this).volume; }, function (v) {
      v = Number(v);
      if (!(v >= 0 && v <= 1)) throw new DOMException('The volume provided is outside the range [0, 1].', 'IndexSizeError');
      const s = mediaState(this);
      if (s.volume === v) return;
      s.volume = v;
      if (s.player) O.mediaCmd('volume', s.player, v, this.muted || !!s.hushed);
      fireMedia(this, 'volumechange');
    }),
    muted: accessor(function () { const s = mediaState(this); return s.muted === null ? this.hasAttribute('muted') : s.muted; }, function (v) {
      const s = mediaState(this);
      v = !!v;
      if (this.muted === v) { s.muted = v; return; }
      s.muted = v;
      if (s.player) O.mediaCmd('volume', s.player, s.volume, v || !!s.hushed);
      fireMedia(this, 'volumechange');
    }),
    defaultMuted: accessor(function () { return this.hasAttribute('muted'); }, function (v) { if (v) this.setAttribute('muted', ''); else this.removeAttribute('muted'); }),
    playbackRate: accessor(function () { return mediaState(this).rate; }, function (r) {
      const s = mediaState(this);
      r = Number(r);
      if (!Number.isFinite(r)) throw new TypeError('The provided double value is non-finite.');
      if (s.rate === r) return;
      s.time = mediaTime(s); s.timeAt = mediaNow();
      s.rate = r;
      if (s.player) O.mediaCmd('rate', s.player, r);
      fireMedia(this, 'ratechange');
    }),
    defaultPlaybackRate: accessor(function () { return mediaState(this).defaultRate; }, function (r) { mediaState(this).defaultRate = Number(r); fireMedia(this, 'ratechange'); }),
    preservesPitch: accessor(() => true, () => {}),
    textTracks: accessor(function () { const s = mediaState(this); return s.textTracks || (s.textTracks = new TrackList()); }),
    audioTracks: accessor(function () { const s = mediaState(this); return s.audioTracks || (s.audioTracks = new TrackList()); }),
    videoTracks: accessor(function () { const s = mediaState(this); return s.videoTracks || (s.videoTracks = new TrackList()); }),
    sinkId: accessor(() => ''),
  });
  class TrackList extends EventTarget {
    get length() { return 0; }
    getTrackById() { return null; }
    [Symbol.iterator]() { return [][Symbol.iterator](); }
  }
  Object.assign(mediaProto, {
    load() { loadMedia(this); },
    canPlayType(t) { return O.mediaCanPlay(String(t)); },
    play() {
      const s = mediaState(this);
      if (s.error && s.error.code === 4) return Promise.reject(new DOMException('The element has no supported sources.', 'NotSupportedError'));
      if (s.network === 0) loadMedia(this);
      if (s.paused && O.wants()[0] === 'block') {
        return Promise.reject(new DOMException("play() failed because the user didn't interact with the document first.", 'NotAllowedError'));
      }
      if (s.ended && s.rate >= 0) seekMedia(this, 0);
      const p = new Promise((resolve, reject) => s.playPromises.push({ resolve, reject }));
      if (s.paused) {
        s.paused = false;
        s.timeAt = mediaNow();
        if (s.player) O.mediaCmd('play', s.player);
        fireMedia(this, 'play');
        if (s.ready < 3) fireMedia(this, 'waiting');
        else notifyPlaying(this, s);
      } else if (s.ready >= 3) settlePlay(s, true);
      return p;
    },
    pause() {
      const s = mediaState(this);
      if (s.network === 0) loadMedia(this);
      if (s.paused) return;
      s.time = mediaTime(s); s.timeAt = mediaNow();
      s.paused = true;
      if (s.player) O.mediaCmd('pause', s.player);
      fireMedia(this, 'timeupdate');
      fireMedia(this, 'pause');
      settlePlay(s, false, new DOMException('The play() request was interrupted by a call to pause().', 'AbortError'));
    },
    fastSeek(t) { seekMedia(this, t); },
    addTextTrack(kind, label = '', language = '') { return { kind, label, language, mode: 'hidden', cues: [], activeCues: [], addCue() {}, removeCue() {}, addEventListener() {}, removeEventListener() {} }; },
    setSinkId() { return Promise.resolve(); },
    captureStream() { throw new DOMException('Not supported', 'NotSupportedError'); },
  });
  Object.assign(H.HTMLMediaElement, { NETWORK_EMPTY: 0, NETWORK_IDLE: 1, NETWORK_LOADING: 2, NETWORK_NO_SOURCE: 3, HAVE_NOTHING: 0, HAVE_METADATA: 1, HAVE_CURRENT_DATA: 2, HAVE_FUTURE_DATA: 3, HAVE_ENOUGH_DATA: 4 });
  Object.assign(mediaProto, { NETWORK_EMPTY: 0, NETWORK_IDLE: 1, NETWORK_LOADING: 2, NETWORK_NO_SOURCE: 3, HAVE_NOTHING: 0, HAVE_METADATA: 1, HAVE_CURRENT_DATA: 2, HAVE_FUTURE_DATA: 3, HAVE_ENOUGH_DATA: 4 });
  Object.defineProperties(H.HTMLVideoElement.prototype, {
    videoWidth: accessor(function () { return mediaState(this).width; }),
    videoHeight: accessor(function () { return mediaState(this).height; }),
  });
  Object.assign(H.HTMLVideoElement.prototype, {
    getVideoPlaybackQuality() {
      const s = mediaState(this);
      return { creationTime: O.now(), totalVideoFrames: s.frames, droppedVideoFrames: 0, corruptedVideoFrames: 0 };
    },
    requestVideoFrameCallback(cb) {
      const el = this;
      return requestAnimationFrame((now) => {
        const s = mediaState(el);
        cb(now, { presentationTime: now, expectedDisplayTime: now, width: s.width, height: s.height, mediaTime: mediaTime(s), presentedFrames: s.frames, processingDuration: 0 });
      });
    },
    cancelVideoFrameCallback(id) { cancelAnimationFrame(id); },
    requestPictureInPicture() { return Promise.reject(new DOMException('Picture-in-Picture is not supported', 'NotSupportedError')); },
  });

  let nextMediaSource = 0;
  let nextSourceBuffer = 0;
  const sourceBuffers = new Map(); // id -> SourceBuffer
  class SourceBufferList extends EventTarget {
    constructor() { super(); Object.defineProperty(this, '_l', { value: [] }); }
    get length() { return this._l.length; }
    [Symbol.iterator]() { return this._l[Symbol.iterator](); }
    _sync() {
      for (let i = 0; i < Math.max(this._l.length + 1, 8); i++) {
        if (i < this._l.length) Object.defineProperty(this, i, { value: this._l[i], configurable: true, enumerable: true });
        else delete this[i];
      }
    }
    _add(sb) { this._l.push(sb); this._sync(); dispatch(this, trusted(new Event('addsourcebuffer'))); }
    _remove(sb) { const i = this._l.indexOf(sb); if (i >= 0) { this._l.splice(i, 1); this._sync(); dispatch(this, trusted(new Event('removesourcebuffer'))); } }
  }
  class MediaSource extends EventTarget {
    constructor() {
      super();
      Object.defineProperties(this, {
        _id: { value: ++nextMediaSource },
        _state: { value: { readyState: 'closed', el: null, player: 0 }, writable: true },
        _duration: { value: NaN, writable: true },
        sourceBuffers: { value: new SourceBufferList() },
        activeSourceBuffers: { value: new SourceBufferList() },
      });
    }
    static isTypeSupported(t) { return O.mediaTypeSupported(String(t)); }
    get readyState() { return this._state.readyState; }
    get duration() { return this._state.readyState === 'closed' ? NaN : this._duration; }
    set duration(d) {
      d = Number(d);
      if (Number.isNaN(d) || d < 0) throw new TypeError('The provided double value is not valid.');
      if (this._state.readyState !== 'open') throw new DOMException('The MediaSource\'s readyState is not \'open\'.', 'InvalidStateError');
      if (this.sourceBuffers._l.some((b) => b.updating)) throw new DOMException('A SourceBuffer is updating.', 'InvalidStateError');
      this._setDuration(d);
    }
    _setDuration(d) {
      if (this._duration === d) return;
      this._duration = d;
      O.mediaCmd('duration', this._id, d);
      const el = this._state.el;
      if (el) { const s = mediaState(el); s.duration = d; fireMedia(el, 'durationchange'); }
    }
    get handle() { return this; }
    addSourceBuffer(type) {
      type = String(type);
      if (!type) throw new TypeError('The type provided is empty.');
      if (!MediaSource.isTypeSupported(type)) throw new DOMException('The type provided (\'' + type + '\') is unsupported.', 'NotSupportedError');
      if (this._state.readyState !== 'open') throw new DOMException('The MediaSource\'s readyState is not \'open\'.', 'InvalidStateError');
      const sb = new SourceBuffer(this, type);
      O.mediaCmd('addSourceBuffer', this._id, sb._id, type);
      this.sourceBuffers._add(sb);
      this.activeSourceBuffers._add(sb);
      return sb;
    }
    removeSourceBuffer(sb) {
      if (!this.sourceBuffers._l.includes(sb)) throw new DOMException('The SourceBuffer provided is not contained in this MediaSource.', 'NotFoundError');
      if (sb.updating) sb.abort();
      sb._removed = true;
      O.mediaCmd('removeSourceBuffer', sb._id);
      sourceBuffers.delete(sb._id);
      this.sourceBuffers._remove(sb);
      this.activeSourceBuffers._remove(sb);
    }
    endOfStream(error) {
      if (this._state.readyState !== 'open') throw new DOMException('The MediaSource\'s readyState is not \'open\'.', 'InvalidStateError');
      if (this.sourceBuffers._l.some((b) => b.updating)) throw new DOMException('A SourceBuffer is updating.', 'InvalidStateError');
      this._state.readyState = 'ended';
      dispatch(this, trusted(new Event('sourceended')));
      if (error === 'decode' || error === 'network') {
        const el = this._state.el;
        if (el) {
          const s = mediaState(el);
          s.error = new MediaError(error === 'decode' ? 3 : 2, 'MediaSource endOfStream(' + error + ')');
          fireMedia(el, 'error');
        }
        return;
      }
      // The duration becomes the end of what is buffered.
      let end = 0;
      for (const b of this.sourceBuffers._l) if (b._buffered.length) end = Math.max(end, b._buffered[b._buffered.length - 1][1]);
      if (end > 0 && (Number.isNaN(this._duration) || end > this._duration)) this._setDuration(end);
      O.mediaCmd('eos', this._id);
    }
    setLiveSeekableRange() {}
    clearLiveSeekableRange() {}
    _attach(el, player) {
      this._state.el = el;
      this._state.player = player;
      O.mediaCmd('attach', player, el.__oxideId, this._id);
      const s = mediaState(el);
      mediaVolume(el, s);
      if (s.rate !== 1) O.mediaCmd('rate', player, s.rate);
      setTimeout(() => {
        if (this._state.el !== el) return;
        this._state.readyState = 'open';
        dispatch(this, trusted(new Event('sourceopen')));
      }, 0);
    }
    _detach() {
      this._state.el = null;
      this._state.readyState = 'closed';
      this._duration = NaN;
      for (const b of [...this.sourceBuffers._l]) { b._removed = true; sourceBuffers.delete(b._id); this.sourceBuffers._remove(b); this.activeSourceBuffers._remove(b); }
      dispatch(this, trusted(new Event('sourceclose')));
    }
    _reopen() {
      if (this._state.readyState === 'ended') { this._state.readyState = 'open'; dispatch(this, trusted(new Event('sourceopen'))); }
    }
  }
  MediaSource.canConstructInDedicatedWorker = false;
  class SourceBuffer extends EventTarget {
    constructor(ms, type) {
      super();
      Object.defineProperties(this, {
        _id: { value: ++nextSourceBuffer },
        _ms: { value: ms },
        _type: { value: type, writable: true },
        _buffered: { value: [], writable: true },
        _updating: { value: false, writable: true },
        _removed: { value: false, writable: true },
        _offset: { value: 0, writable: true },
        _window: { value: [0, Infinity], writable: true },
        _mode: { value: 'segments', writable: true },
      });
      sourceBuffers.set(this._id, this);
      this.audioTracks = new TrackList(); this.videoTracks = new TrackList(); this.textTracks = new TrackList();
    }
    get updating() { return this._updating; }
    get buffered() {
      if (this._removed) throw new DOMException('This SourceBuffer has been removed from the parent media source.', 'InvalidStateError');
      return new TimeRanges(this._buffered);
    }
    get mode() { return this._mode; }
    set mode(m) { if (m === 'segments' || m === 'sequence') this._mode = m; }
    get timestampOffset() { return this._offset; }
    set timestampOffset(v) {
      this._check();
      this._offset = Number(v);
      O.mediaCmd('offset', this._id, this._offset);
    }
    get appendWindowStart() { return this._window[0]; }
    set appendWindowStart(v) { this._check(); this._window[0] = Number(v); O.mediaCmd('window', this._id, this._window[0], this._window[1]); }
    get appendWindowEnd() { return this._window[1]; }
    set appendWindowEnd(v) { this._check(); this._window[1] = Number(v); O.mediaCmd('window', this._id, this._window[0], this._window[1]); }
    _check() {
      if (this._removed) throw new DOMException('This SourceBuffer has been removed from the parent media source.', 'InvalidStateError');
      if (this._updating) throw new DOMException('This SourceBuffer is still processing an \'appendBuffer\' or \'remove\' operation.', 'InvalidStateError');
    }
    _start() {
      this._check();
      this._ms._reopen();
      this._updating = true;
      dispatch(this, trusted(new Event('updatestart')));
    }
    appendBuffer(data) {
      let bytes;
      if (data instanceof ArrayBuffer) bytes = new Uint8Array(data);
      else if (ArrayBuffer.isView(data)) bytes = new Uint8Array(data.buffer, data.byteOffset, data.byteLength);
      else throw new TypeError('The provided value is not of type \'(ArrayBuffer or ArrayBufferView)\'.');
      this._start();
      // A copy: the page may reuse its buffer once the call returns.
      O.mediaCmd('append', this._id, bytes.slice());
    }
    remove(start, end) {
      start = Number(start); end = Number(end);
      if (!(start >= 0) || !(end > start)) throw new TypeError('The start and end provided are not valid.');
      this._start();
      O.mediaCmd('remove', this._id, start, end);
    }
    abort() {
      if (this._removed) throw new DOMException('This SourceBuffer has been removed from the parent media source.', 'InvalidStateError');
      O.mediaCmd('abort', this._id);
      if (this._updating) {
        this._updating = false;
        this._aborted = (this._aborted || 0) + 1;
        dispatch(this, trusted(new Event('abort')));
        dispatch(this, trusted(new Event('updateend')));
      }
      this._window = [0, Infinity];
    }
    changeType(type) {
      if (!MediaSource.isTypeSupported(String(type))) throw new DOMException('The type provided is unsupported.', 'NotSupportedError');
      this._check();
      this._type = String(type);
      O.mediaCmd('changeType', this._id, this._type);
    }
    _done(ev) {
      // An answer for an operation that abort() already ended.
      if (this._aborted) { this._aborted--; this._buffered = ev.buffered || this._buffered; return; }
      this._updating = false;
      if (ev.buffered) this._buffered = ev.buffered;
      if (ev.error) {
        dispatch(this, trusted(new Event('error')));
        dispatch(this, trusted(new Event('updateend')));
        try { if (this._ms.readyState === 'open') this._ms.endOfStream('decode'); } catch (e) { /* already ended */ }
        return;
      }
      if (ev.init) {
        const el = this._ms._state.el;
        // The first init segment sets the duration if the page hasn't.
        if (Number.isNaN(this._ms._duration)) this._ms._setDuration(ev.init.duration === null ? Infinity : ev.init.duration);
        if (el && ev.init.video && !mediaState(el).width) { const s = mediaState(el); s.width = ev.init.width; s.height = ev.init.height; }
      }
      dispatch(this, trusted(new Event('update')));
      dispatch(this, trusted(new Event('updateend')));
      const el = this._ms._state.el;
      if (el) {
        const s = mediaState(el);
        const now = mediaNow();
        if (!s.lastProgress || now - s.lastProgress > 0.35) { s.lastProgress = now; fireMedia(el, 'progress'); }
      }
    }
  }
  global.__oxide_mediaEvent = (json) => {
    const ev = JSON.parse(json);
    if (ev.type === 'appended' || ev.type === 'removed') {
      const sb = sourceBuffers.get(ev.sb);
      if (sb) sb._done(ev);
      return;
    }
    const el = mediaPlayers.get(ev.player);
    if (!el) return;
    const s = mediaState(el);
    switch (ev.type) {
      case 'meta':
        if (ev.init.duration !== null) s.duration = ev.init.duration;
        if (ev.init.video && !s.width) { s.width = ev.init.width; s.height = ev.init.height; }
        break;
      case 'state': {
        const prevEnd = s.buffered.length ? s.buffered[s.buffered.length - 1][1] : 0;
        s.buffered = ev.buffered;
        const curEnd = s.buffered.length ? s.buffered[s.buffered.length - 1][1] : 0;
        if (!s.source && curEnd > prevEnd) {
          const now = mediaNow();
          if (!s.lastProgress || now - s.lastProgress > 0.35) { s.lastProgress = now; fireMedia(el, 'progress'); }
        }
        if (!s.source && ev.ready >= 4) s.network = 1;
        setReady(el, s, ev.ready);
        break;
      }
      case 'duration':
        s.duration = ev.duration;
        fireMedia(el, 'durationchange');
        break;
      case 'resize':
        if (s.width !== ev.width || s.height !== ev.height) { s.width = ev.width; s.height = ev.height; fireMedia(el, 'resize'); }
        break;
      case 'time':
        if (s.seeking) break;
        if (s.clockRunning && ev.playing && !s.paused) s.frames += Math.round(Math.max(0, ev.time - s.time) * 30);
        s.time = ev.time; s.timeAt = mediaNow(); s.clockRunning = ev.playing;
        s.wasTime = true;
        timeupdate(el, s, false);
        break;
      case 'seeked':
        if (!s.seeking) break;
        s.seeking = false;
        s.time = s.seekTarget; s.timeAt = mediaNow();
        timeupdate(el, s, true);
        fireMedia(el, 'seeked');
        break;
      case 'ended':
        if (el.loop) { seekMedia(el, 0); break; }
        s.time = Number.isFinite(s.duration) ? s.duration : s.time; s.timeAt = mediaNow(); s.clockRunning = false;
        s.ended = true;
        timeupdate(el, s, true);
        if (!s.paused) { s.paused = true; if (s.player) O.mediaCmd('pause', s.player); fireMedia(el, 'pause'); }
        fireMedia(el, 'ended');
        break;
      case 'error':
        s.error = new MediaError(3, ev.message);
        s.network = 1;
        fireMedia(el, 'error');
        settlePlay(s, false, new DOMException(ev.message, 'NotSupportedError'));
        break;
      case 'unsupported':
        detachMedia(el, s);
        if (s.activeSource) {
          dispatch(s.activeSource, trusted(new Event('error')));
          if (tryNextCandidate(el, s)) break;
        }
        failNoSource(el, s, ev.message);
        break;
    }
  };
  // The user's languages, or what may play by itself, are others now.
  global.__oxide_wants = (languages) => {
    for (const el of mediaPlayers.values()) { const s = mediaState(el); if (s.player) mediaVolume(el, s); }
    if (languages) dispatch(global, new Event('languagechange'));
  };
  // Elements the parser created with a source (or `autoplay`) load once scripts run.
  global.__oxide_mediaParsed = () => {
    for (const el of document.querySelectorAll('video, audio')) {
      if (mediaState(el).network !== 0) continue;
      if (el.hasAttribute('src') || el.querySelector('source')) {
        loadMedia(el);
        if (el.autoplay) el.play().catch(() => {});
      }
    }
  };

  // SVG. The DOM keeps no namespaces, so an element is SVG when it was created in the
  // SVG namespace or sits under an <svg> (where the parser put it).
  const SVG_NS = 'http://www.w3.org/2000/svg';
  const svgCreated = new Set();
  const svgCase = new Map(['altGlyph', 'clipPath', 'feBlend', 'feColorMatrix', 'feComponentTransfer', 'feComposite', 'feConvolveMatrix',
    'feDiffuseLighting', 'feDisplacementMap', 'feDistantLight', 'feDropShadow', 'feFlood', 'feFuncA', 'feFuncB', 'feFuncG', 'feFuncR',
    'feGaussianBlur', 'feImage', 'feMerge', 'feMergeNode', 'feMorphology', 'feOffset', 'fePointLight', 'feSpecularLighting',
    'feSpotLight', 'feTile', 'feTurbulence', 'foreignObject', 'linearGradient', 'radialGradient', 'textPath'].map((n) => [n.toLowerCase(), n]));
  class SVGElement extends Element {
    get tagName() { return this.localName; }
    get localName() { const n = O.nodeName(this.__oxideId).toLowerCase(); return svgCase.get(n) || n; }
    get namespaceURI() { return SVG_NS; }
    get ownerSVGElement() { for (let e = this.parentElement; e; e = e.parentElement) if (e.localName === 'svg') return e; return null; }
    get viewportElement() { return this.ownerSVGElement; }
    get className() { const v = O.getAttr(this.__oxideId, 'class') ?? ''; return { baseVal: v, animVal: v }; }
    set className(v) { O.setAttr(this.__oxideId, 'class', String(v)); }
  }
  give(SVGElement.prototype, ['style', 'dataset', 'focus', 'blur']);
  Object.defineProperty(SVGElement.prototype, 'tabIndex', Object.getOwnPropertyDescriptor(HTMLElement.prototype, 'tabIndex'));
  reflect(SVGElement.prototype, 'str', ['nonce']);
  const S = { SVGElement };
  const svgTags = new Map();
  const svg = (name, tags, parent) => { const C = iface(name, parent); S[name] = C; for (const t of tags) svgTags.set(t, C); return C; };
  svg('SVGGraphicsElement', [], SVGElement);
  svg('SVGGeometryElement', [], S.SVGGraphicsElement);
  Object.assign(S.SVGGraphicsElement.prototype, {
    getBBox() { const r = O.rect(this.__oxideId); return mkRect(0, 0, r ? r[2] : 0, r ? r[3] : 0); },
    getCTM() { return null; },
    getScreenCTM() { return null; },
  });
  Object.assign(S.SVGGeometryElement.prototype, { getTotalLength() { return 0; }, isPointInFill() { return false; }, isPointInStroke() { return false; } });
  for (const [name, tags, parent] of [
    ['SVGSVGElement', ['svg'], 'SVGGraphicsElement'], ['SVGGElement', ['g'], 'SVGGraphicsElement'], ['SVGUseElement', ['use'], 'SVGGraphicsElement'],
    ['SVGDefsElement', ['defs'], 'SVGGraphicsElement'], ['SVGSymbolElement', ['symbol'], 'SVGElement'],
    ['SVGTextElement', ['text'], 'SVGGraphicsElement'], ['SVGTSpanElement', ['tspan'], 'SVGGraphicsElement'],
    ['SVGImageElement', ['image'], 'SVGGraphicsElement'], ['SVGForeignObjectElement', ['foreignobject'], 'SVGGraphicsElement'],
    ['SVGPathElement', ['path'], 'SVGGeometryElement'], ['SVGRectElement', ['rect'], 'SVGGeometryElement'],
    ['SVGCircleElement', ['circle'], 'SVGGeometryElement'], ['SVGEllipseElement', ['ellipse'], 'SVGGeometryElement'],
    ['SVGLineElement', ['line'], 'SVGGeometryElement'], ['SVGPolylineElement', ['polyline'], 'SVGGeometryElement'],
    ['SVGPolygonElement', ['polygon'], 'SVGGeometryElement'], ['SVGLinearGradientElement', ['lineargradient'], 'SVGElement'],
    ['SVGRadialGradientElement', ['radialgradient'], 'SVGElement'], ['SVGStopElement', ['stop'], 'SVGElement'],
    ['SVGClipPathElement', ['clippath'], 'SVGElement'], ['SVGMaskElement', ['mask'], 'SVGElement'], ['SVGPatternElement', ['pattern'], 'SVGElement'],
    ['SVGTitleElement', ['title'], 'SVGElement'], ['SVGDescElement', ['desc'], 'SVGElement'], ['SVGStyleElement', ['style'], 'SVGElement'],
    ['SVGFilterElement', ['filter'], 'SVGElement'], ['SVGAElement', ['a'], 'SVGGraphicsElement'],
  ]) svg(name, tags, S[parent]);
  Object.assign(S.SVGSVGElement.prototype, {
    createSVGPoint() { return { x: 0, y: 0, matrixTransform() { return { x: this.x, y: this.y }; } }; },
    createSVGRect() { return mkRect(0, 0, 0, 0); },
    getElementById(id) { return this.querySelector('[id="' + String(id).replace(/["\\]/g, '\\$&') + '"]'); },
    pauseAnimations() {}, unpauseAnimations() {}, suspendRedraw() { return 0; }, unsuspendRedraw() {}, forceRedraw() {},
  });

  // The interface of an element's wrapper.
  function elementProto(id) {
    const name = O.nodeName(id).toLowerCase();
    let isSvg = name === 'svg' || svgCreated.has(id);
    if (!isSvg && svgTags.has(name))
      for (let p = O.parent(id); p !== null; p = O.parent(p))
        if (O.nodeType(p) === 1 && O.nodeName(p).toLowerCase() === 'svg') { isSvg = true; break; }
    if (isSvg) return (svgTags.get(name) || SVGElement).prototype;
    const C = htmlTags.get(name);
    if (C) return C.prototype;
    return name.includes('-') ? HTMLElement.prototype : H.HTMLUnknownElement.prototype;
  }

  class DocumentFragment extends Node {
    get nodeType() { return 11; }
    get nodeName() { return '#document-fragment'; }
    getElementById(id) { return this.querySelector('[id="' + String(id).replace(/["\\]/g, '\\$&') + '"]'); }
  }

  // document.all, the legacy HTMLAllCollection. The object has [[IsHTMLDDA]]: typeof
  // gives "undefined", it's falsy and `== null`, but `undefined === document.all` is
  // false. Sanitizers rely on that last part (polymer-resin passes falsy values
  // through with `v || v === document.all ? check(v) : v`). Indexing (`all[0]`)
  // isn't supported: the object can't also be a proxy; `item(i)` works.
  class PluginArray { item() { return null; } namedItem() { return null; } refresh() {} *[Symbol.iterator]() {} }
  class MimeTypeArray { item() { return null; } namedItem() { return null; } *[Symbol.iterator]() {} }
  Object.assign(global, { PluginArray, MimeTypeArray });
  class HTMLAllCollection {
    constructor() { throw new TypeError('Illegal constructor'); }
    get length() { return allOf(this).length; }
    item(i) {
      if (i === undefined) return null;
      const n = Number(i);
      if (String(i) === String(n >>> 0)) return allOf(this)[n] || null;
      return this.namedItem(i);
    }
    namedItem(name) {
      const k = String(name);
      const named = ['a', 'button', 'embed', 'form', 'frame', 'frameset', 'iframe', 'img', 'input', 'map', 'meta', 'object', 'select', 'textarea'];
      const hits = allOf(this).filter((e) => e.id === k || (named.includes(e.localName) && e.getAttribute('name') === k));
      return hits.length === 0 ? null : hits.length === 1 ? hits[0] : hits;
    }
    *[Symbol.iterator]() { yield* allOf(this); }
    get [Symbol.toStringTag]() { return 'HTMLAllCollection'; }
  }
  const allCollections = new WeakMap(); // collection -> its document
  const allOf = (c) => Array.from(allCollections.get(c).querySelectorAll('*'));
  const documentAll = new WeakMap(); // document -> collection
  function allFor(doc) {
    let c = documentAll.get(doc);
    if (c === undefined) {
      c = O.allCollection(HTMLAllCollection.prototype);
      allCollections.set(c, doc);
      documentAll.set(doc, c);
    }
    return c;
  }

  let documentFonts = null;
  // `document.open`, `write` and `close` (write.rs). While the page is parsed, a script
  // writes after itself; later, writing replaces the document.
  let opened = false;
  const parsing = () => readyState === 'loading' && !opened;
  function openDocument() {
    O.openDocument();
    opened = true;
    readyState = 'loading';
  }
  function closeDocument() {
    runWritten(O.closeDocument());
    opened = false;
    readyState = 'interactive';
    setTimeout(() => {
      if (opened) return;
      global.__oxide_lifecycle('interactive');
      global.__oxide_lifecycle('complete');
      const frame = global.frameElement;
      if (frame) frame.__oxideRealm.fire(frame, 'load');
    }, 0);
  }
  function writeText(html) {
    if (O.noScripts()) return;
    let writer = -1;
    if (!opened) {
      if (parsing()) {
        if (!currentScript || !currentScript.isConnected) return;
        writer = currentScript.__oxideId;
      } else if (currentScript && currentScript.hasAttribute('src')) {
        // A script that loaded on its own can't know where the parser is.
        reportWarn("Failed to execute 'write' on 'Document': It isn't possible to write into a document from an asynchronously-loaded external script unless it is explicitly opened.");
        return;
      } else openDocument();
    }
    runWritten(O.writeHtml(html, writer));
  }
  // Runs scripts whose end has been written.
  function runWritten(scripts) {
    for (const id of scripts) {
      const was = currentScript, el = wrap(id);
      currentScript = el;
      let ok = true;
      try { ok = O.runWritten(id); } catch (e) { reportError(e); }
      currentScript = was;
      if (el.hasAttribute('src')) dispatch(el, trusted(new Event(ok ? 'load' : 'error')));
    }
    updateImagesIn(0);
  }

  class Document extends Node {
    get all() { return allFor(this); }
    get documentElement() { return wrap(O.docEl()); }
    get head() { return wrap(O.head()); }
    get body() { return wrap(O.body()); }
    get title() { return O.title(); }
    set title(v) { O.setTitle(String(v)); }
    get readyState() { return readyState; }
    get currentScript() { return currentScript; }
    get cookie() { return O.getCookie(); }
    set cookie(v) { O.setCookie(String(v)); }
    get location() { return location; }
    set location(v) { location.href = v; }
    set location(v) { location.href = v; }
    get defaultView() { return global; }
    get hidden() { return false; }
    get visibilityState() { return 'visible'; }
    get activeElement() { const f = O.focused(); return f === null ? this.body : wrap(f); }
    get referrer() { return ''; }
    get URL() { return location.href; }
    get documentURI() { return location.href; }
    get domain() { const o = O.origin(); return o === 'null' ? '' : new URL(o).hostname; }
    get textContent() { return null; }
    set textContent(_) {}
    get doctype() { return this.childNodes.find((n) => n.nodeType === 10) || null; }
    get characterSet() { return 'UTF-8'; }
    get charset() { return 'UTF-8'; }
    get contentType() { return 'text/html'; }
    get compatMode() { return O.quirks() && this === document ? 'BackCompat' : 'CSS1Compat'; }
    get scrollingElement() { return this.documentElement; }
    get forms() { return live(this, 'forms', HTMLCollection, false, () => idsOf(this.querySelectorAll('form'))); }
    get images() { return live(this, 'images', HTMLCollection, false, () => idsOf(this.querySelectorAll('img'))); }
    get links() { return live(this, 'links', HTMLCollection, false, () => idsOf(this.querySelectorAll('a[href], area[href]'))); }
    get scripts() { return live(this, 'scripts', HTMLCollection, false, () => idsOf(this.querySelectorAll('script'))); }
    get embeds() { return live(this, 'embeds', HTMLCollection, false, () => idsOf(this.querySelectorAll('embed'))); }
    get plugins() { return this.embeds; }
    get anchors() { return live(this, 'anchors', HTMLCollection, false, () => idsOf(this.querySelectorAll('a[name]'))); }
    get lastModified() { const d = new Date(), p = (n) => String(n).padStart(2, '0'); return `${p(d.getMonth() + 1)}/${p(d.getDate())}/${d.getFullYear()} ${p(d.getHours())}:${p(d.getMinutes())}:${p(d.getSeconds())}`; }
    get fonts() { return documentFonts; }
    get implementation() {
      return {
        createHTMLDocument: (t) => createDetachedDocument(t),
        createDocumentType: (name, publicId, systemId) => wrap(O.createDoctype(String(name), String(publicId), String(systemId))),
        hasFeature: () => true,
      };
    }
    createElement(t) { return wrap(O.createElement(String(t))); }
    createElementNS(ns, t) {
      const name = String(t).replace(/^.*:/, '');
      if (ns !== SVG_NS) return this.createElement(name);
      const id = O.createElement(name.toLowerCase());
      svgCreated.add(id);
      return wrap(id);
    }
    createTextNode(s) { return wrap(O.createText(String(s))); }
    createComment(s) { return wrap(O.createComment(String(s))); }
    createAttribute(n) { return newAttr(String(n).toLowerCase(), '', null); }
    createAttributeNS(_, n) { return newAttr(String(n).replace(/^.*:/, ''), '', null); }
    createDocumentFragment() { const id = O.createElement('oxide-fragment'); fragments.add(id); return wrap(id); }
    // Legacy `createEvent(interface)` + `initXEvent(…)`.
    createEvent(kind) {
      const k = String(kind).toLowerCase().replace(/s$/, '');
      const C = { customevent: CustomEvent, mouseevent: MouseEvent, uievent: UIEvent, keyboardevent: KeyboardEvent, focusevent: FocusEvent, messageevent: MessageEvent, wheelevent: WheelEvent, touchevent: TouchEvent, compositionevent: CompositionEvent, animationevent: AnimationEvent, transitionevent: TransitionEvent, hashchangeevent: HashChangeEvent, popstateevent: PopStateEvent, dragevent: DragEvent, storageevent: StorageEvent, pointerevent: PointerEvent, inputevent: InputEvent, errorevent: ErrorEvent, progressevent: ProgressEvent }[k] || Event;
      const e = new C('');
      if (!e.initMouseEvent) e.initMouseEvent = function (type, bubbles, cancelable) { this.initEvent(type, bubbles, cancelable); };
      if (!e.initUIEvent) e.initUIEvent = function (type, bubbles, cancelable, view, detail) { this.initEvent(type, bubbles, cancelable); this.view = view; this.detail = detail; };
      if (!e.initKeyboardEvent) e.initKeyboardEvent = function (type, bubbles, cancelable) { this.initEvent(type, bubbles, cancelable); };
      return e;
    }
    getElementById(i) { return wrap(O.byId(String(i))); }
    querySelector(s) { return wrap(qsa(0, s, true)[0] ?? -1); }
    querySelectorAll(s) { return wrapAll(qsa(0, s, false)); }
    getElementsByTagName(t) { return byTagName(this, t); }
    getElementsByTagNameNS(_, t) { return byTagName(this, t); }
    getElementsByClassName(c) { return Element.prototype.getElementsByClassName.call(this, c); }
    getElementsByName(n) {
      const sel = `[name="${CSS.escape(String(n))}"]`;
      return live(this, sel, NodeList, false, () => idsOf(this.querySelectorAll(sel)));
    }
    hasFocus() { return true; }
    write(...s) { if (this === document) writeText(s.join('')); }
    writeln(...s) { this.write(...s, '\n'); }
    // A document that is still being parsed goes on.
    open() { if (this === document && !(parsing() || opened)) openDocument(); return this; }
    close() { if (this === document && opened) closeDocument(); }
    execCommand() { return false; }
    elementFromPoint(x, y) { return elementsAt(this, x, y)[0] || null; }
    elementsFromPoint(x, y) { return elementsAt(this, x, y); }
  }

  for (const [C, names] of [[DocumentFragment, ['children', 'childElementCount', 'firstElementChild', 'lastElementChild', 'append', 'prepend',
    'replaceChildren', 'querySelector', 'querySelectorAll']], [Document, ['children', 'childElementCount', 'firstElementChild',
    'lastElementChild', 'append', 'prepend', 'replaceChildren']]])
    for (const k of names) Object.defineProperty(C.prototype, k, Object.getOwnPropertyDescriptor(Element.prototype, k));
  for (const k of fromElement) delete Element.prototype[k];
  // Reflected above for every element, but they belong to specific interfaces only.
  for (const k of ['content', 'async', 'defer', 'tabIndex']) delete Element.prototype[k];

  // <template>: its contents live in a fragment. The parser leaves them as the
  // template's children; they move into the fragment the first time it's asked for.
  const templateContents = new Map(); // template id -> fragment id
  function templateContent(id) {
    let f = templateContents.get(id);
    if (f === undefined) {
      f = O.createElement('oxide-fragment');
      fragments.add(f);
      for (let c = O.firstChild(id); c !== null; c = O.firstChild(id)) O.insertBefore(f, c, -1);
      templateContents.set(id, f);
      otherDocuments.set(f, templateOwnerDocument());
    }
    return wrap(f);
  }
  Object.defineProperties(H.HTMLTemplateElement.prototype, {
    content: accessor(function () { return templateContent(this.__oxideId); }),
    innerHTML: accessor(
      function () { return O.innerHTML(templateContent(this.__oxideId).__oxideId); },
      function (v) { O.setInnerHTML(templateContent(this.__oxideId).__oxideId, String(v)); }),
  });
  // Clones keep what the arena can't express: fragments stay fragments, SVG elements
  // stay SVG, and templates bring their contents.
  function copyNode(node, deep) {
    if (isShadowRoot(node)) throw new DOMException('ShadowRoot nodes are not clonable.', 'NotSupportedError');
    const id = O.cloneNode(node.__oxideId, !!deep);
    if (fragments.has(node.__oxideId)) fragments.add(id);
    if (svgCreated.has(node.__oxideId)) svgCreated.add(id);
    const clone = wrap(id);
    if (deep) {
      const from = [node.__oxideId, ...O.elementsNamed('template', node.__oxideId)];
      const to = [id, ...O.elementsNamed('template', id)];
      for (let i = 0; i < from.length && i < to.length; i++) {
        const src = templateContents.get(from[i]);
        if (src !== undefined && O.nodeName(to[i]) === 'TEMPLATE') templateContent(to[i]).appendChild(copyNode(wrap(src), true));
      }
    }
    return clone;
  }
  // Custom elements in a copy made for the page's document are upgraded before the call
  // returns: Polymer sets properties on them right after `importNode`, and one set before
  // the upgrade hides the class's accessor for good. Copies for inert documents stay plain.
  Node.prototype.cloneNode = function (deep) {
    const clone = copyNode(this, deep);
    if (ceRegistry.size && nodeDocument(this.__oxideId) === document) ceUpgradeTree(clone);
    return clone;
  };
  Document.prototype.importNode = function (node, deep) {
    if (node === document || (node && node.nodeType === 9)) throw new DOMException('The node provided is a document.', 'NotSupportedError');
    const from = foreign(node);
    if (from) return copyForeign(node, !!deep, from);
    const copy = copyNode(node, deep);
    if (ceRegistry.size && this === document) ceUpgradeTree(copy);
    return copy;
  };
  Document.prototype.adoptNode = function (node) {
    if (node && node.nodeType === 9) throw new DOMException('The node provided is a document.', 'NotSupportedError');
    const from = foreign(node);
    if (from && !from.isFragment(node)) return adopt(node, from);
    if (node.parentNode) node.parentNode.removeChild(node);
    return node;
  };

  // ---------------------------------------------------------------- ranges
  // DOM Ranges: boundary points are (node, offset); offsets count UTF-16 units in
  // character data and children elsewhere. The document keeps those of live ranges (see
  // ranges.rs), as every change of it can move them; but not in other windows' documents.
  // (And an attribute is in no tree at all.)
  const apart = (n) => foreign(n) || n.nodeType === 2;
  const nodeLength = (n) => (n.nodeType === 2 ? 0 : foreign(n) ? (n.data === undefined ? n.childNodes : n.data).length : O.nodeLength(n.__oxideId));
  const indexOf = (n) => {
    if (!foreign(n)) return O.indexOf(n.__oxideId);
    let i = 0;
    for (let c = n.previousSibling; c; c = c.previousSibling) i++;
    return i;
  };
  function treeRoot(n) { while (n.parentNode) n = n.parentNode; return n; }
  // -1, 0 or 1: where boundary point (a, ao) is relative to (b, bo).
  function comparePoints(a, ao, b, bo) {
    if (a === b) return ao === bo ? 0 : ao < bo ? -1 : 1;
    if (b.contains(a)) {
      // a is inside b: find b's child that holds a.
      let c = a; while (c.parentNode !== b) c = c.parentNode;
      return indexOf(c) < bo ? -1 : 1;
    }
    if (a.contains(b)) return -comparePoints(b, bo, a, ao);
    const pos = a.compareDocumentPosition(b);
    return pos & 4 ? -1 : 1;
  }
  let rangesMade = 0;
  const droppedRanges = new FinalizationRegistry((id) => O.rangeDrop(id));
  class AbstractRange {
    get startContainer() { return this._x[0]; }
    get startOffset() { return this._x[1]; }
    get endContainer() { return this._x[2]; }
    get endOffset() { return this._x[3]; }
    get collapsed() { return this.startContainer === this.endContainer && this.startOffset === this.endOffset; }
  }
  class StaticRange extends AbstractRange {
    constructor(init) {
      super();
      if (!init || !init.startContainer || !init.endContainer) throw new TypeError("Failed to construct 'StaticRange': the ends must be Nodes");
      const { startContainer: a, startOffset: ao, endContainer: b, endOffset: bo } = init;
      if (a.nodeType === 10 || a.nodeType === 2 || b.nodeType === 10 || b.nodeType === 2) throw new DOMException('A StaticRange can\'t start or end in such a node.', 'InvalidNodeTypeError');
      Object.defineProperty(this, '_x', { value: [a, Number(ao) >>> 0, b, Number(bo) >>> 0] });
    }
  }
  class Range extends AbstractRange {
    constructor() {
      super();
      const id = ++rangesMade;
      Object.defineProperties(this, { _id: { value: id }, _x: { value: null, writable: true }, _nodes: { value: null, writable: true } });
      droppedRanges.register(this, id);
      this._put(document, 0, document, 0);
    }
    _put(a, ao, b, bo) {
      this._nodes = [a, b];
      this._x = apart(a) || apart(b) ? [a, ao, b, bo] : null;
      if (!this._x) O.rangePut(this._id, a.__oxideId, ao, b.__oxideId, bo);
      if (selection._range === this) selection._changed();
    }
    _node(i) {
      if (this._x) return this._x[2 * i];
      const id = O.rangeNode(this._id, i), was = this._nodes[i];
      return was.__oxideId === id ? was : (this._nodes[i] = wrap(id));
    }
    get startContainer() { return this._node(0); }
    get startOffset() { return this._x ? this._x[1] : O.rangeAt(this._id, 0); }
    get endContainer() { return this._node(1); }
    get endOffset() { return this._x ? this._x[3] : O.rangeAt(this._id, 1); }
    get commonAncestorContainer() {
      let a = this.startContainer;
      const b = this.endContainer;
      while (a !== b && !a.contains(b)) a = a.parentNode;
      return a;
    }
    _check(node, offset) {
      if (!node || typeof node.nodeType !== 'number') throw new TypeError('The place given is not in a Node');
      if (node.nodeType === 10) throw new DOMException('The node provided is a doctype.', 'InvalidNodeTypeError');
      if (offset > nodeLength(node)) throw new DOMException(`The offset ${offset} is larger than the node's length (${nodeLength(node)}).`, 'IndexSizeError');
    }
    setStart(node, offset) {
      offset = Number(offset) >>> 0; this._check(node, offset);
      const e = this.endContainer, eo = this.endOffset;
      if (treeRoot(node) !== treeRoot(e) || comparePoints(node, offset, e, eo) > 0) this._put(node, offset, node, offset);
      else this._put(node, offset, e, eo);
    }
    setEnd(node, offset) {
      offset = Number(offset) >>> 0; this._check(node, offset);
      const s = this.startContainer, so = this.startOffset;
      if (treeRoot(node) !== treeRoot(s) || comparePoints(node, offset, s, so) < 0) this._put(node, offset, node, offset);
      else this._put(s, so, node, offset);
    }
    _parent(n) {
      if (!n || typeof n.nodeType !== 'number') throw new TypeError('The place given is not at a Node');
      const p = n.parentNode;
      if (!p) throw new DOMException('the given Node has no parent.', 'InvalidNodeTypeError');
      return p;
    }
    setStartBefore(n) { this.setStart(this._parent(n), indexOf(n)); }
    setStartAfter(n) { this.setStart(this._parent(n), indexOf(n) + 1); }
    setEndBefore(n) { this.setEnd(this._parent(n), indexOf(n)); }
    setEndAfter(n) { this.setEnd(this._parent(n), indexOf(n) + 1); }
    collapse(toStart) {
      const i = toStart ? 0 : 1, n = this._node(i), at = toStart ? this.startOffset : this.endOffset;
      this._put(n, at, n, at);
    }
    selectNode(n) {
      const p = this._parent(n);
      const i = indexOf(n);
      this._put(p, i, p, i + 1);
    }
    selectNodeContents(n) {
      if (n.nodeType === 10) throw new DOMException('The node provided is a doctype.', 'InvalidNodeTypeError');
      this._put(n, 0, n, nodeLength(n));
    }
    cloneRange() { const r = new Range(); r._put(this.startContainer, this.startOffset, this.endContainer, this.endOffset); return r; }
    detach() {}
    compareBoundaryPoints(how, other) {
      how = Number(how) & 0xffff;
      if (how > 3) throw new DOMException('The comparison method provided must be one of the four of Range.', 'NotSupportedError');
      if (treeRoot(this.startContainer) !== treeRoot(other.startContainer)) throw new DOMException('The two Ranges are not in the same tree.', 'WrongDocumentError');
      const [a, ao] = how === 0 || how === 3 ? [this.startContainer, this.startOffset] : [this.endContainer, this.endOffset];
      const [b, bo] = how === 0 || how === 1 ? [other.startContainer, other.startOffset] : [other.endContainer, other.endOffset];
      return comparePoints(a, ao, b, bo);
    }
    comparePoint(node, offset) {
      offset = Number(offset) >>> 0;
      if (treeRoot(node) !== treeRoot(this.startContainer)) throw new DOMException('The node provided and the Range are not in the same tree.', 'WrongDocumentError');
      this._check(node, offset);
      if (comparePoints(node, offset, this.startContainer, this.startOffset) < 0) return -1;
      if (comparePoints(node, offset, this.endContainer, this.endOffset) > 0) return 1;
      return 0;
    }
    isPointInRange(node, offset) {
      if (treeRoot(node) !== treeRoot(this.startContainer)) return false;
      return this.comparePoint(node, offset) === 0;
    }
    intersectsNode(node) {
      const p = node.parentNode;
      if (treeRoot(node) !== treeRoot(this.startContainer)) return false;
      if (!p) return true;
      const i = indexOf(node);
      return comparePoints(p, i, this.endContainer, this.endOffset) < 0 && comparePoints(p, i + 1, this.startContainer, this.startOffset) > 0;
    }
    toString() {
      const { startContainer: s, startOffset: so, endContainer: e, endOffset: eo } = this;
      if (s === e && s.nodeType === 3) return s.data.slice(so, eo);
      let out = s.nodeType === 3 ? s.data.slice(so) : '';
      const root = this.commonAncestorContainer;
      const walk = document.createTreeWalker(root, 4);
      for (let t = walk.nextNode(); t; t = walk.nextNode())
        if (t !== s && t !== e && this.intersectsNode(t) && comparePoints(t, 0, s, so) >= 0 && comparePoints(t, t.data.length, e, eo) <= 0) out += t.data;
      if (e.nodeType === 3 && e !== s) out += e.data.slice(0, eo);
      return out;
    }
    // The spec's "clone/extract the contents": `extract` moves nodes out (and trims
    // partially selected text), otherwise they're copied.
    _contents(extract) {
      const frag = document.createDocumentFragment();
      if (this.collapsed) return frag;
      const { startContainer: s, startOffset: so, endContainer: e, endOffset: eo } = this;
      const isData = (n) => n.nodeType === 3 || n.nodeType === 8;
      if (s === e && isData(s)) {
        const c = s.cloneNode(false); c.data = s.data.slice(so, eo); frag.appendChild(c);
        if (extract) s.replaceData(so, eo - so, '');
        return frag;
      }
      const common = this.commonAncestorContainer;
      const firstPartial = s.contains(e) ? null : (() => { let c = s; while (c.parentNode !== common) c = c.parentNode; return c; })();
      const lastPartial = e.contains(s) ? null : (() => { let c = e; while (c.parentNode !== common) c = c.parentNode; return c; })();
      const after = firstPartial ? [common, indexOf(firstPartial) + 1] : [s, so];
      const contained = common.childNodes.filter((c) => c !== firstPartial && c !== lastPartial && comparePoints(c.parentNode, indexOf(c), s, so) >= 0 && comparePoints(c.parentNode, indexOf(c) + 1, e, eo) <= 0);
      const partial = (child, from, fromOff, to, toOff) => {
        if (isData(child)) {
          const c = child.cloneNode(false); c.data = child.data.slice(fromOff, toOff); frag.appendChild(c);
          if (extract) child.replaceData(fromOff, toOff - fromOff, '');
          return;
        }
        const c = child.cloneNode(false); frag.appendChild(c);
        const sub = new Range(); sub.setStart(from, fromOff); sub.setEnd(to, toOff);
        c.appendChild(sub._contents(extract));
      };
      if (firstPartial) partial(firstPartial, s, so, firstPartial, nodeLength(firstPartial));
      for (const c of contained) frag.appendChild(extract ? c : c.cloneNode(true));
      if (lastPartial) partial(lastPartial, lastPartial, 0, e, eo);
      // Where the contents were.
      if (extract) this._put(after[0], after[1], after[0], after[1]);
      return frag;
    }
    cloneContents() { return this._contents(false); }
    extractContents() { return this._contents(true); }
    deleteContents() { this._contents(true); }
    insertNode(node) {
      const s = this.startContainer, so = this.startOffset, text = s.nodeType === 3;
      if (s.nodeType === 8 || s.nodeType === 2 || s === node || (text && !s.parentNode)) throw new DOMException('A node can\'t be put there.', 'HierarchyRequestError');
      const p = text ? s.parentNode : s;
      let next = text ? s.splitText(so) : s.childNodes[so] || null;
      if (next === node) next = node.nextSibling;
      if (node.parentNode) node.parentNode.removeChild(node);
      const at = (next ? indexOf(next) : nodeLength(p)) + (node.nodeType === 11 ? nodeLength(node) : 1);
      p.insertBefore(node, next);
      if (this.collapsed) this.setEnd(p, at);
    }
    surroundContents(parent) {
      const { startContainer: s, endContainer: e } = this;
      const cut = (n, other) => { for (; n && n !== other && !n.contains(other); n = n.parentNode) if (n.nodeType !== 3) return true; return false; };
      if (cut(s, e) || cut(e, s)) throw new DOMException('The Range has partially selected a non-Text node.', 'InvalidStateError');
      if ([9, 10, 11].includes(parent.nodeType)) throw new DOMException('The node provided can\'t be around anything.', 'InvalidNodeTypeError');
      const f = this.extractContents();
      while (parent.firstChild) parent.removeChild(parent.firstChild);
      this.insertNode(parent);
      parent.appendChild(f);
      this.selectNode(parent);
    }
    createContextualFragment(h) { const f = document.createDocumentFragment(); O.setInnerHTML(f.__oxideId, String(h)); return f; }
    getBoundingClientRect() {
      const n = this.startContainer.nodeType === 1 ? this.startContainer.childNodes[this.startOffset] || this.startContainer : this.startContainer.parentElement;
      return n && n.getBoundingClientRect ? n.getBoundingClientRect() : mkRect(0, 0, 0, 0);
    }
    getClientRects() { return [this.getBoundingClientRect()]; }
  }
  Object.assign(Range, { START_TO_START: 0, START_TO_END: 1, END_TO_END: 2, END_TO_START: 3 });
  Object.assign(Range.prototype, { START_TO_START: 0, START_TO_END: 1, END_TO_END: 2, END_TO_START: 3 });
  // The page's selection: what the user selects in the browser (`__oxide_select`), or a
  // script here, which the browser then shows.
  const inPage = (node) => !apart(node) && node.isConnected;
  class Selection {
    constructor() {
      Object.defineProperties(this, {
        _range: { value: null, writable: true }, _back: { value: false, writable: true }, _soon: { value: false, writable: true },
      });
    }
    // The range, unless it has left the page.
    get _r() { return this._range && inPage(this._range.startContainer) ? this._range : null; }
    _use(range, back = false) {
      if (!range && !this._range) return;
      this._range = range;
      this._back = back;
      this._changed();
    }
    _changed() {
      // (One that has left the page doesn't come back with its node.)
      const r = this._range = this._r;
      O.selection(r && !r._x ? r._id : -1, this._back);
      if (this._soon) return;
      this._soon = true;
      addTimer(() => { this._soon = false; dispatch(document, trusted(new Event('selectionchange'))); }, 0, false, [], false);
    }
    get rangeCount() { return this._r ? 1 : 0; }
    get isCollapsed() { const r = this._r; return !r || r.collapsed; }
    get type() { const r = this._r; return !r ? 'None' : r.collapsed ? 'Caret' : 'Range'; }
    get direction() { return this.isCollapsed ? 'none' : this._back ? 'backward' : 'forward'; }
    get anchorNode() { const r = this._r; return r && (this._back ? r.endContainer : r.startContainer); }
    get anchorOffset() { const r = this._r; return !r ? 0 : this._back ? r.endOffset : r.startOffset; }
    get focusNode() { const r = this._r; return r && (this._back ? r.startContainer : r.endContainer); }
    get focusOffset() { const r = this._r; return !r ? 0 : this._back ? r.startOffset : r.endOffset; }
    get baseNode() { return this.anchorNode; }
    get baseOffset() { return this.anchorOffset; }
    get extentNode() { return this.focusNode; }
    get extentOffset() { return this.focusOffset; }
    getRangeAt(i) { const r = this._r; if (!r || Number(i) >>> 0) throw new DOMException(`${i} is not a valid index.`, 'IndexSizeError'); return r; }
    addRange(r) {
      if (!(r instanceof Range)) throw new TypeError("Failed to execute 'addRange' on 'Selection': parameter 1 is not of type 'Range'.");
      if (!this._r && inPage(r.startContainer)) this._use(r);
    }
    removeRange(r) {
      if (!(r instanceof Range)) throw new TypeError("Failed to execute 'removeRange' on 'Selection': parameter 1 is not of type 'Range'.");
      if (this._r !== r) throw new DOMException('The given range isn\'t in document.', 'NotFoundError');
      this._use(null);
    }
    removeAllRanges() { this._use(null); }
    empty() { this._use(null); }
    collapse(node, offset = 0) {
      if (node === null || node === undefined) { this._use(null); return; }
      const r = new Range();
      r._check(node, offset = Number(offset) >>> 0);
      if (!inPage(node)) return;
      r._put(node, offset, node, offset);
      this._use(r);
    }
    setPosition(node, offset) { this.collapse(node, offset); }
    _collapseTo(start) {
      const r = this._r;
      if (!r) throw new DOMException('There is no selection.', 'InvalidStateError');
      if (start) this.collapse(r.startContainer, r.startOffset); else this.collapse(r.endContainer, r.endOffset);
    }
    collapseToStart() { this._collapseTo(true); }
    collapseToEnd() { this._collapseTo(false); }
    selectAllChildren(node) {
      if (node.nodeType === 10) throw new DOMException('The node provided is a doctype.', 'InvalidNodeTypeError');
      if (inPage(node)) this.setBaseAndExtent(node, 0, node, node.nodeType === 3 || node.nodeType === 8 ? 0 : nodeLength(node));
    }
    setBaseAndExtent(a, ao, f, fo) {
      if (typeof (a && a.nodeType) !== 'number' || typeof (f && f.nodeType) !== 'number') throw new TypeError("Failed to execute 'setBaseAndExtent' on 'Selection': the ends must be Nodes.");
      const r = new Range();
      ao = Number(ao) >>> 0; fo = Number(fo) >>> 0;
      if (ao > nodeLength(a) || fo > nodeLength(f)) throw new DOMException('The offset is larger than the node\'s length.', 'IndexSizeError');
      if (!inPage(a) || !inPage(f)) return;
      r._check(a, ao); r._check(f, fo);
      const back = treeRoot(a) === treeRoot(f) && comparePoints(a, ao, f, fo) > 0;
      if (back) r._put(f, fo, a, ao); else { r.setStart(a, ao); r.setEnd(f, fo); }
      this._use(r, back);
    }
    extend(node, offset = 0) {
      if (!inPage(node)) return;
      if (!this._r) throw new DOMException('There is no selection to extend.', 'InvalidStateError');
      new Range()._check(node, offset = Number(offset) >>> 0);
      this.setBaseAndExtent(this.anchorNode, this.anchorOffset, node, offset);
    }
    containsNode(node, partly = false) {
      const r = this._r;
      if (!r || !inPage(node) || treeRoot(node) !== treeRoot(r.startContainer)) return false;
      if (partly) return r.intersectsNode(node);
      return comparePoints(r.startContainer, r.startOffset, node, 0) <= 0 && comparePoints(r.endContainer, r.endOffset, node, nodeLength(node)) >= 0;
    }
    deleteFromDocument() { const r = this._r; if (r) r.deleteContents(); }
    modify() {}
    toString() { const r = this._r; return r ? r.toString() : ''; }
  }
  const selection = new Selection();
  // What the user selected: (where from, where to), or nothing any more. → whether it is
  // what the page has now.
  global.__oxide_select = (a, ao, f, fo) => {
    // The page took the press for itself; or a slider did.
    if (pointerAt.taken === 2 || (pointerAt.taken && a !== null)) return false;
    if (a === null) { selection._use(null); return true; }
    // Pages know what is in a shadow tree by its host.
    const outside = (n, at) => {
      for (let root = treeRoot(n); root.host && root !== document; root = treeRoot(n)) { n = root.host; at = indexOf(n); n = n.parentNode; }
      return [n, at];
    };
    let from = wrap(a), to = wrap(f);
    if (!from.isConnected || !to.isConnected) return false;
    [from, ao] = outside(from, ao);
    [to, fo] = outside(to, fo);
    if ((from !== to || ao !== fo) && selection.isCollapsed
      && !dispatch(from.nodeType === 3 ? from.parentNode : from, trusted(new Event('selectstart', { bubbles: true, cancelable: true, composed: true })))) {
      pointerAt.taken = 2;
      O.pressTaken();
      return false;
    }
    // (That may have changed the page.)
    if (!from.isConnected || !to.isConnected) return false;
    ao = Math.min(ao, nodeLength(from)); fo = Math.min(fo, nodeLength(to));
    selection.setBaseAndExtent(from, ao, to, fo);
    return true;
  };
  Document.prototype.createRange = function () { return new Range(); };
  Document.prototype.getSelection = function () { return selection; };

  // A separate document (`createHTMLDocument`, `DOMParser`): a detached <html> subtree in
  // the same arena, so scratch work (e.g. jQuery's feature tests) never touches the page.
  class DetachedDocument extends Document {
    get nodeType() { return 9; }
    get nodeName() { return '#document'; }
    get documentElement() { return wrap(this.__html); }
    get head() { return wrap(O.children(this.__html)[0] ?? -1); }
    get body() { return wrap(O.children(this.__html)[1] ?? -1); }
    get title() { const t = this.querySelector('title'); return t ? t.textContent : ''; }
    set title(v) { let t = this.querySelector('title'); if (!t) { t = this.createElement('title'); this.head.appendChild(t); } t.textContent = String(v); }
    get readyState() { return 'complete'; }
    get defaultView() { return null; }
    querySelector(s) { return wrap(qsa(this.__html, s, true)[0] ?? -1); }
    querySelectorAll(s) { return wrapAll(qsa(this.__html, s, false)); }
    getElementById(i) { return this.querySelector('#' + String(i).replace(/([^\w-])/g, '\\$1')); }
    get childNodes() { return [this.documentElement]; }
    get firstChild() { return this.documentElement; }
  }
  function createDetachedDocument(title) {
    const html = O.createElement('html');
    O.insertBefore(html, O.createElement('head'), -1);
    O.insertBefore(html, O.createElement('body'), -1);
    const d = Object.create(DetachedDocument.prototype);
    otherDocuments.set(html, d);
    Object.defineProperty(d, '__html', { value: html });
    // The wrapper's own id is the <html>, so node operations stay inside it.
    Object.defineProperty(d, '__oxideId', { value: html });
    if (title !== undefined) d.title = title;
    return d;
  }
  class DOMParser {
    parseFromString(str, _type) {
      const d = createDetachedDocument();
      O.setInnerHTML(d.__html, String(str));
      return d;
    }
  }

  // DOM Parsing and Serialization, 'XML serialization'. Attributes have no namespaces here,
  // so `xlink:` ones get theirs declared by name.
  const HTML_NS = 'http://www.w3.org/1999/xhtml', XLINK_NS = 'http://www.w3.org/1999/xlink';
  const XML_ESCAPES = { '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', '\t': '&#9;', '\n': '&#10;', '\r': '&#13;' };
  const escapeXml = (s, attribute) => String(s).replace(attribute ? /[&<>"\t\n\r]/g : /[&<>]/g, (c) => XML_ESCAPES[c]);
  const XML_VOID = /^(area|base|basefont|bgsound|br|col|embed|frame|hr|img|input|keygen|link|meta|param|source|track|wbr)$/;
  function toXml(node, ns, xlink) {
    const all = (n) => Array.from(n.childNodes, (c) => toXml(c, ns, xlink)).join('');
    switch (node.nodeType) {
      case 1: break;
      case 3: return escapeXml(node.data);
      case 8: return `<!--${node.data}-->`;
      case 9: case 11: return all(node);
      case 10: {
        const { name, publicId, systemId } = node;
        return `<!DOCTYPE ${name}${publicId ? ` PUBLIC "${publicId}"` : systemId ? ' SYSTEM' : ''}${systemId ? ` "${systemId}"` : ''}>`;
      }
      default: throw new TypeError("Failed to execute 'serializeToString' on 'XMLSerializer': this node can't be written as XML.");
    }
    const name = node.namespaceURI === HTML_NS ? node.localName : node.tagName;
    let out = '<' + name;
    if (node.namespaceURI !== ns) { ns = node.namespaceURI; out += ` xmlns="${escapeXml(ns ?? '', true)}"`; }
    for (const a of node.attributes) {
      if (a.name === 'xmlns') continue;
      if (a.name === 'xmlns:xlink') { if (xlink) continue; xlink = true; }
      if (a.name.startsWith('xlink:') && !xlink) { out += ` xmlns:xlink="${XLINK_NS}"`; xlink = true; }
      out += ` ${a.name}="${escapeXml(a.value, true)}"`;
    }
    const inside = all(name === 'template' && ns === HTML_NS ? node.content : node);
    if (inside) return `${out}>${inside}</${name}>`;
    if (ns !== HTML_NS) return out + '/>';
    return XML_VOID.test(name) ? out + ' />' : `${out}></${name}>`;
  }
  class XMLSerializer {
    serializeToString(root) {
      if (!(root instanceof Node)) throw new TypeError("Failed to execute 'serializeToString' on 'XMLSerializer': parameter 1 is not of type 'Node'.");
      return toXml(root, null, false);
    }
  }

  // ---------------------------------------------------------------- console
  function fmt(v) {
    if (typeof v === 'string') return v;
    if (v instanceof Error) return (v.name || 'Error') + ': ' + v.message;
    if (v && typeof v.__oxideId === 'number') return '<' + String(v.nodeName).toLowerCase() + '>';
    if (typeof v === 'object' && v !== null) { try { return JSON.stringify(v); } catch (_) { return String(v); } }
    return String(v);
  }
  const out = (level) => (...args) => O.log(level, args.map(fmt).join(' '));
  // An exception nothing caught: `error` at the window (`window.onerror` gets its legacy
  // arguments), then the console unless a handler dealt with it.
  let reporting = false;
  function handledByWindow(error, filename, lineno, colno) {
    if (reporting) return false;
    reporting = true;
    try {
      return !dispatch(global, trusted(new ErrorEvent('error', { cancelable: true, message: 'Uncaught ' + fmt(error), filename, lineno, colno, error })));
    } finally { reporting = false; }
  }
  function reportError(e) {
    const at = /(?:\(|at )([^\s()]+):(\d+):(\d+)\)?/.exec((e && e.stack) || '') || [];
    if (handledByWindow(e, at[1] || '', Number(at[2]) || 0, Number(at[3]) || 0)) return;
    O.log('error', 'Uncaught ' + fmt(e) + (e && e.stack ? '\n' + e.stack : ''));
  }
  // The text of a script at a `blob:` URL (`null`: no such object).
  global.__oxide_blobText = (url) => { const b = blobStore.get(url); return isBlob(b) ? O.decodeUtf8(b._bytes) : null; };
  global.__oxide_uncaught = (e, file, line, column) => handledByWindow(e, String(file ?? ''), line, column);
  global.reportError = function (e) {
    if (!arguments.length) throw new TypeError("Failed to execute 'reportError': 1 argument required, but only 0 present.");
    reportError(e);
  };
  function reportWarn(m) { O.log('warn', m); }
  const counters = new Map(); const timersByLabel = new Map();
  global.console = {
    log: out('log'), info: out('log'), debug: out('debug'), warn: out('warn'), error: out('error'), trace: out('debug'),
    dir: out('log'), dirxml: out('log'), table: out('log'), group: out('log'), groupCollapsed: out('log'), groupEnd() {},
    assert(c, ...a) { if (!c) out('error')('Assertion failed:', ...a); },
    count(l = 'default') { const n = (counters.get(l) || 0) + 1; counters.set(l, n); out('log')(l + ': ' + n); },
    countReset(l = 'default') { counters.delete(l); },
    time(l = 'default') { timersByLabel.set(l, O.now()); },
    timeEnd(l = 'default') { const t = timersByLabel.get(l); if (t !== undefined) out('log')(l + ': ' + (O.now() - t).toFixed(1) + 'ms'); timersByLabel.delete(l); },
    timeLog(l = 'default') { const t = timersByLabel.get(l); if (t !== undefined) out('log')(l + ': ' + (O.now() - t).toFixed(1) + 'ms'); },
  };

  // ---------------------------------------------------------------- timers
  const timers = new Map();
  function addTimer(fn, ms, repeat, args, raf) {
    const id = O.setTimer(Number(ms) || 0, repeat);
    timers.set(id, { fn, args, repeat, raf });
    return id;
  }
  // (Their delay is a `long`: what is too large for one is another number, often 0.)
  global.setTimeout = (fn, ms, ...args) => addTimer(fn, ms | 0, false, args, false);
  global.setInterval = (fn, ms, ...args) => addTimer(fn, ms | 0, true, args, false);
  global.clearTimeout = global.clearInterval = (id) => { if (timers.delete(id)) O.clearTimer(id); };
  global.requestAnimationFrame = (fn) => addTimer(fn, 16, false, [], true);
  global.cancelAnimationFrame = global.clearTimeout;
  global.requestIdleCallback = (fn) => addTimer(() => fn({ didTimeout: false, timeRemaining: () => 10 }), 1, false, [], false);
  global.cancelIdleCallback = global.clearTimeout;
  global.queueMicrotask = (fn) => { Promise.resolve().then(fn); };

  // ---------------------------------------------------------------- location & history
  const parts = () => O.urlParts(O.href(), '');
  const bare = (u) => u.split('#', 1)[0];
  // Goes to an address. One that differs from the page's in its fragment only (or not at
  // all, if it has one) is a place in the page. `replace`: in place of the history entry.
  function goTo(url, replace) {
    const to = O.resolve(String(url));
    if (to.includes('#') && bare(to) === bare(O.href())) goToFragment(to, replace);
    else O.navigate(to, !!replace);
  }
  // Scripts that navigate before the page has loaded leave no entry for it.
  const scriptGoes = (url, replace) => goTo(url, replace || readyState !== 'complete');
  function withPart(name, v) { const u = new URL(O.href()); u[name] = String(v); scriptGoes(u.href); }
  class Location {
    get href() { return O.href(); } set href(v) { scriptGoes(v); }
    get protocol() { return parts()[1]; } set protocol(v) { withPart('protocol', v); }
    get host() { return parts()[2]; } set host(v) { withPart('host', v); }
    get hostname() { return parts()[3]; } set hostname(v) { withPart('hostname', v); }
    get port() { return parts()[4]; } set port(v) { withPart('port', v); }
    get pathname() { return parts()[5]; } set pathname(v) { withPart('pathname', v); }
    get search() { return parts()[6]; } set search(v) { withPart('search', v); }
    get hash() { return parts()[7]; }
    set hash(v) {
      const u = new URL(O.href()); u.hash = String(v);
      if ((u.hash || '#') !== (parts()[7] || '#')) goToFragment(u.hash ? u.href : bare(u.href) + '#');
    }
    get origin() { return parts()[8]; }
    get ancestorOrigins() { return { length: 0, item: () => null, contains: () => false }; }
    assign(u) { scriptGoes(u); }
    replace(u) { goTo(u, true); }
    reload() { O.navigate(O.href(), true); }
    toString() { return O.href(); }
    get [Symbol.toStringTag]() { return 'Location'; }
  }
  const location = Object.create(Location.prototype);
  // `location = url` navigates.
  Object.defineProperty(global, 'location', { get: () => location, set(v) { scriptGoes(v); }, enumerable: true, configurable: true });

  // The document's own entries of the tab's session history, and the one it is at. The
  // browser has the tab's whole list and knows these by their ids (`HistoryChange`).
  const entries = [{ id: 0, url: null, state: null, scroll: null }];
  let entryAt = 0, lastEntry = 0, scrollRestoration = 'auto';
  const pageAt = () => [global.scrollX || 0, global.scrollY || 0];
  function record(replace, url, state) {
    const old = entries[entryAt];
    old.url = O.href();
    if (url !== null && !O.setUrl(url)) throw new DOMException(`A history entry with the address '${url}' cannot be created in this document.`, 'SecurityError');
    if (replace) entries[entryAt] = { id: old.id, url: O.href(), state, scroll: old.scroll };
    else {
      old.scroll = pageAt();
      entries.length = entryAt + 1;
      entries.push({ id: ++lastEntry, url: O.href(), state, scroll: null });
      entryAt++;
    }
    O.history(replace ? 'replace' : 'push', entries[entryAt].id, keepable(state));
  }
  // The state as the browser keeps it: it outlives the document.
  const keepable = (state) => {
    if (state === null || state === undefined) return null;
    try { return messaging.serialize(state).json; } catch (_) { return null; }
  };
  global.__oxide_state = (json) => { try { entries[0].state = messaging.deserialize(json, []).value; } catch (_) {} };
  const hashChanged = (oldURL) => {
    const newURL = O.href();
    if (oldURL !== newURL && bare(oldURL) === bare(newURL)) setTimeout(() => dispatch(global, trusted(new HashChangeEvent('hashchange', { oldURL, newURL }))), 0);
  };
  function goToFragment(url, replace) {
    const old = O.href();
    record(replace || url === old, url, null);
    scrollToFragment(true);
    dispatch(global, trusted(new PopStateEvent('popstate', { state: null })));
    hashChanged(old);
  }
  // To entry `i` of the document's own.
  function traverse(i) {
    const old = O.href();
    entries[entryAt].url = old;
    entries[entryAt].scroll = pageAt();
    entryAt = i;
    const e = entries[i];
    O.setUrl(e.url);
    if (bare(old) === bare(O.href())) fragmentTarget();
    dispatch(global, trusted(new PopStateEvent('popstate', { state: e.state })));
    hashChanged(old);
    // Once the page has put back what was there.
    if (scrollRestoration === 'auto' && e.scroll) setTimeout(() => { if (entries[entryAt] === e) scrollElement(document.documentElement, ...e.scroll, 'instant'); }, 50);
  }
  global.__oxide_traverse = (id) => { const i = entries.findIndex((e) => e.id === id); if (i >= 0 && i !== entryAt) traverse(i); };
  function goBy(by) {
    by = Math.trunc(Number(by)) || 0;
    if (!by) { O.navigate(O.href(), true); return; }
    setTimeout(() => {
      const i = entryAt + by;
      if (!entries[i]) { O.history('go', by); return; }
      traverse(i);
      O.history('at', entries[i].id);
    }, 0);
  }
  // What belongs to a `history` object, whichever window's functions are used on it
  // (YouTube calls those of an iframe's).
  const own = (h) => { if (!h || !h.__oxideHistory) throw new TypeError('Illegal invocation'); return h.__oxideHistory; };
  class History {
    get length() { return own(this).length(); }
    get state() { return own(this).state(); }
    get scrollRestoration() { return own(this).restoration(); }
    set scrollRestoration(v) { own(this).restoration(v); }
    pushState(state, _unused, url) { own(this).record(false, url, state); }
    replaceState(state, _unused, url) { own(this).record(true, url, state); }
    go(by) { own(this).go(by); }
    back() { own(this).go(-1); }
    forward() { own(this).go(1); }
    get [Symbol.toStringTag]() { return 'History'; }
  }
  const history = Object.create(History.prototype);
  Object.defineProperty(history, '__oxideHistory', { value: Object.freeze({
    length: () => entries.length,
    state: () => entries[entryAt].state,
    restoration: (v) => { if (v === 'auto' || v === 'manual') scrollRestoration = v; return scrollRestoration; },
    record: (replace, url, state) => record(replace, url === undefined || url === null ? null : String(url), global.structuredClone(state)),
    go: goBy,
  }) });
  Object.assign(global, { Location, History, history });

  // The part of the page its address names, at the top of the view. `clicked`: the address
  // changed; otherwise the page is loading (images arriving above push the part down), and
  // moves only while it is where that put it.
  let fragmentAt = 0;
  function fragmentTarget() {
    const raw = parts()[7].slice(1);
    let name = raw;
    try { name = decodeURIComponent(raw); } catch (_) {}
    const el = (raw && (document.getElementById(raw) || document.getElementById(name) || document.getElementsByName(name).find((e) => e.tagName === 'A'))) || null;
    forms.setTarget(el);
    return { raw, name, el };
  }
  function scrollToFragment(clicked) {
    const { raw, name, el } = fragmentTarget();
    if (!clicked && (!raw || Math.abs(global.scrollY - fragmentAt) > 1)) return;
    if (el) {
      for (let d = el; (d = d.parentElement && d.parentElement.closest('details:not([open])'));) d.setAttribute('open', '');
      el.scrollIntoView(clicked ? undefined : { behavior: 'instant' });
    } else if (clicked && (!raw || name.toLowerCase() === 'top')) global.scrollTo(0, 0);
    fragmentAt = global.scrollY;
  }
  global.open = (url = '', target = '', features = '') => {
    const alone = String(features).toLowerCase().split(/[\s,]+/).some((f) => /^no(opener|referrer)(=(yes|1|true)?)?$/.test(f));
    return openIn(String(url), String(target) || '_blank', !alone);
  };
  global.close = () => { if (global.top === global) O.tellWindow('own', 0, 'close', ''); };

  // ---------------------------------------------------------------- URL
  const { URL, URLSearchParams, TextDecoder, TextEncoder, SubtleCrypto, Blob, File, files } = global.__oxide_shared;
  const { isBlob, toBytes, byteString } = files;
  const { FileReader } = files.readers({ EventTarget, ProgressEvent, dispatch: (t, ev) => dispatch(t, trusted(ev)), base64: (b) => btoa(byteString(b)) });
  global.SubtleCrypto = SubtleCrypto;
  delete global.__oxide_shared;
  URL.createObjectURL = (b) => { const u = 'blob:' + O.origin() + '/' + (++blobUrls); blobStore.set(u, b); return u; };
  URL.revokeObjectURL = (u) => { blobStore.delete(String(u)); };

  // ---------------------------------------------------------------- fetch & XHR
  // ---------------------------------------------------------------- encoding, blobs, forms
  // Timers of the page itself, so that it goes on while a big file is read.
  files.pauseWith(() => new Promise((r) => addTimer(r, 0, false, [], false)));
  Blob.prototype.stream = function () {
    let it;
    return new ReadableStream({
      pull(c) {
        it ??= files.pieces(this._blob);
        const { value, done } = it.next();
        if (done) c.close(); else c.enqueue(value.slice());
      },
      _blob: this,
    }, { highWaterMark: 0 });
  };
  let blobUrls = 0;
  const blobStore = new Map();

  const entriesFor = (form, submitter) => {
    const list = entryList(form, submitter);
    if (!list) throw new DOMException('The form is being submitted.', 'InvalidStateError');
    return list;
  };
  const entryValue = (v, name) => (!isBlob(v) ? String(v) : name === undefined && v instanceof File ? v
    : files.fileOf(v._parts, name ?? v.name ?? 'blob', v.type, v.lastModified ?? Date.now()));
  class FormData {
    constructor(form, submitter) { Object.defineProperty(this, '_e', { value: form !== undefined && form !== null ? entriesFor(form, submitter || null) : [] }); }
    append(k, v, name) { this._e.push([String(k), entryValue(v, name)]); }
    set(k, v, name) {
      k = String(k);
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
    const enc = new TextEncoder();
    const esc = (s) => s.replace(/\n/g, '%0A').replace(/\r/g, '%0D').replace(/"/g, '%22');
    const lines = (s) => String(s).replace(/\r\n?|\n/g, '\r\n');
    const parts = [];
    for (const [k, v] of entries) {
      if (isBlob(v)) {
        parts.push(enc.encode('--' + boundary + '\r\nContent-Disposition: form-data; name="' + esc(lines(k)) + '"; filename="' + esc(v.name) + '"\r\nContent-Type: ' + (v.type || 'application/octet-stream') + '\r\n\r\n'));
        parts.push(v, enc.encode('\r\n'));
      } else {
        parts.push(enc.encode('--' + boundary + '\r\nContent-Disposition: form-data; name="' + esc(lines(k)) + '"\r\n\r\n' + lines(v) + '\r\n'));
      }
    }
    parts.push(enc.encode('--' + boundary + '--\r\n'));
    return { blob: new Blob(parts), type: 'multipart/form-data; boundary=' + boundary };
  }
  // Fetch "extract a body": → { text | bytes | blob, type }.
  function extractBody(body) {
    if (body === undefined || body === null) return null;
    if (typeof body === 'string') return { text: body, type: 'text/plain;charset=UTF-8' };
    if (body instanceof URLSearchParams) return { text: body.toString(), type: 'application/x-www-form-urlencoded;charset=UTF-8' };
    if (body instanceof FormData) return multipart(body._e);
    if (isBlob(body)) return { blob: body, type: body.type || null };
    const b = toBytes(body);
    if (b) return { bytes: b, type: null };
    return { text: String(body), type: 'text/plain;charset=UTF-8' };
  }

  // ---------------------------------------------------------------- streams
  // ReadableStream with default readers (WHATWG Streams): enough for `response.body`
  // readers and pages that build their own streams. Network bodies arrive as one chunk
  // (the browser hands responses over whole).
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
    const st = rsState(stream);
    if (st.state === 'closed') return Promise.resolve();
    if (st.state === 'errored') return Promise.reject(st.error);
    st.queue.length = 0;
    rsClose(stream);
    try { return Promise.resolve(st.source.cancel ? st.source.cancel.call(st.source, reason) : undefined).then(() => undefined); } catch (e) { return Promise.reject(e); }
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
      rsState(this._stream).reader = null;
      this._stream = null;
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
    tee() {
      const reader = this.getReader();
      let c1, c2;
      const pump = () => reader.read().then(({ value, done }) => {
        if (done) { try { c1.close(); } catch (e) { /* cancelled */ } try { c2.close(); } catch (e) { /* cancelled */ } return; }
        try { c1.enqueue(value); } catch (e) { /* cancelled */ }
        try { c2.enqueue(value); } catch (e) { /* cancelled */ }
      }, (e) => { c1.error(e); c2.error(e); });
      const a = new ReadableStream({ start(c) { c1 = c; }, pull: pump });
      const b = new ReadableStream({ start(c) { c2 = c; }, pull: pump });
      return [a, b];
    }
    async pipeTo(dest, opts = {}) {
      const reader = this.getReader();
      const writer = dest.getWriter();
      try {
        for (;;) {
          const { value, done } = await reader.read();
          if (done) break;
          await writer.write(value);
        }
        if (!opts.preventClose) await writer.close();
      } finally { reader.releaseLock(); writer.releaseLock(); }
    }
    pipeThrough(pair, opts) { this.pipeTo(pair.writable, opts).catch(() => {}); return pair.readable; }
    values(opts = {}) {
      const reader = this.getReader();
      return {
        next: () => reader.read().then((r) => { if (r.done) reader.releaseLock(); return r; }),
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
  // ---------------------------------------------------------------- fetch
  const pending = new Map();
  class Headers {
    constructor(init) {
      this._h = new Map();
      if (init) for (const [k, v] of (init instanceof Headers ? init._h : Array.isArray(init) ? init : Object.entries(init))) this.append(k, v);
    }
    get(k) { return this._h.get(String(k).toLowerCase()) ?? null; }
    has(k) { return this._h.has(String(k).toLowerCase()); }
    set(k, v) { this._h.set(String(k).toLowerCase(), String(v).trim()); }
    append(k, v) { const key = String(k).toLowerCase(); const old = this._h.get(key); this._h.set(key, old === undefined ? String(v).trim() : old + ', ' + String(v).trim()); }
    delete(k) { this._h.delete(String(k).toLowerCase()); }
    forEach(f) { this._h.forEach((v, k) => f(v, k, this)); }
    keys() { return this._h.keys(); }
    values() { return this._h.values(); }
    entries() { return this._h.entries(); }
    getSetCookie() { return []; }
    [Symbol.iterator]() { return this._h.entries(); }
  }
  class Request {
    constructor(input, init = {}) {
      const src = input instanceof Request ? input : null;
      this.url = src ? src.url : O.resolve(String(input));
      this.method = String(init.method || (src && src.method) || 'GET').toUpperCase();
      this.headers = new Headers(init.headers || (src && src.headers));
      this._body = init.body !== undefined ? init.body : src ? src._body : null;
      this.mode = init.mode || (src && src.mode) || 'cors';
      this.credentials = init.credentials || (src && src.credentials) || 'same-origin';
      this.signal = init.signal || (src && src.signal) || null;
      this.cache = init.cache || 'default'; this.redirect = init.redirect || 'follow'; this.referrer = 'about:client';
    }
    clone() { return new Request(this); }
    text() { const b = extractBody(this._body); return b ? bodyRead(b).then((x) => new TextDecoder().decode(x)) : Promise.resolve(''); }
    json() { return this.text().then(JSON.parse); }
  }
  // A body is { text }, { bytes } or { blob } (from extractBody); responses keep bytes exact.
  const bodyText = (b) => (b.text !== undefined ? b.text : b.blob ? b.blob.text() : O.decodeUtf8(b.bytes));
  const bodyBytes = (b) => (b.bytes !== undefined ? b.bytes : b.blob ? b.blob._bytes : new TextEncoder().encode(b.text));
  const bodyRead = (b) => (b.blob ? b.blob.bytes() : Promise.resolve(bodyBytes(b).slice()));
  class Response {
    constructor(body = null, init = {}) {
      const b = extractBody(body) || { text: '' };
      Object.defineProperty(this, '_body', { value: b });
      Object.defineProperty(this, '_null', { value: body === null || body === undefined });
      this.status = init.status ?? 200; this.statusText = init.statusText ?? '';
      this.ok = this.status >= 200 && this.status < 300; this.headers = new Headers(init.headers); this.url = init.url || '';
      if (b.type && body !== null && !(body instanceof Uint8Array) && !this.headers.has('content-type')) this.headers.set('content-type', b.type);
      this.redirected = false; this.type = init.type || 'basic'; this.bodyUsed = false;
    }
    // The body as a stream (one chunk: responses arrive whole); reading it uses the body.
    get body() {
      if (this._null) return null;
      if (!this._stream) {
        const resp = this;
        if (resp._body.blob) {
          const r = resp._body.blob.stream().getReader();
          const pull = (c) => { resp.bodyUsed = true; return r.read().then(({ value, done }) => { if (done) c.close(); else c.enqueue(value); }); };
          Object.defineProperty(this, '_stream', { value: new ReadableStream({ pull }, { highWaterMark: 0 }) });
          return this._stream;
        }
        const stream = new ReadableStream({
          pull(c) {
            resp.bodyUsed = true;
            const bytes = bodyBytes(resp._body);
            if (bytes.length) c.enqueue(bytes.slice());
            c.close();
          },
        }, { highWaterMark: 0 });
        Object.defineProperty(this, '_stream', { value: stream });
      }
      return this._stream;
    }
    _use() { if (this.bodyUsed) return Promise.reject(new TypeError('Body has already been consumed.')); this.bodyUsed = true; return Promise.resolve(this._body); }
    text() { return this._use().then(bodyText); }
    json() { return this.text().then((t) => JSON.parse(t)); }
    arrayBuffer() { return this.bytes().then((b) => b.buffer); }
    bytes() { return this._use().then(bodyRead); }
    blob() { return this._use().then((b) => new Blob([b.blob || bodyBytes(b)], { type: this.headers.get('content-type') || '' })); }
    formData() { return this.text().then((t) => { const f = new FormData(); for (const [k, v] of new URLSearchParams(t)) f.append(k, v); return f; }); }
    clone() {
      if (this.bodyUsed) throw new TypeError('Body has already been consumed.');
      const b = this._body;
      return new Response(this._null ? null : b.blob || (b.bytes !== undefined ? b.bytes.slice() : b.text), { status: this.status, statusText: this.statusText, headers: this.headers, url: this.url, type: this.type });
    }
    static json(data, init = {}) { const h = new Headers(init.headers); if (!h.has('content-type')) h.set('content-type', 'application/json'); return new Response(JSON.stringify(data), { ...init, headers: h }); }
    static error() { return new Response('', { status: 0, type: 'error' }); }
    static redirect(url, status = 302) { return new Response('', { status, headers: { location: String(url) } }); }
  }
  // How a body crosses to the browser: text, a string of bytes, or that and where the files go in it.
  function bodyWire(b) {
    if (!b) return [null, false, null];
    if (b.blob) { const w = files.wire(b.blob); return [w.text, true, w.layout]; }
    return b.bytes ? [byteString(b.bytes), true, null] : [b.text, false, null];
  }
  function startFetch(input, init = {}) {
    const req = input instanceof Request && init && Object.keys(init).length === 0 ? input : new Request(input, init);
    return new Promise((resolve, reject) => {
      const signal = req.signal;
      if (signal && signal.aborted) { reject(signal.reason ?? new DOMException('The operation was aborted.', 'AbortError')); return; }
      if (req.url.startsWith('blob:')) {
        const b = blobStore.get(req.url.split('#')[0]);
        if (!isBlob(b)) reject(new TypeError('Failed to fetch'));
        else resolve(new Response(b, { url: req.url, headers: { 'content-type': b.type, 'content-length': String(b.size) } }));
        return;
      }
      const body = ['GET', 'HEAD'].includes(req.method) ? null : extractBody(req._body);
      if (body && body.type && !req.headers.has('content-type')) req.headers.set('content-type', body.type);
      const flat = [];
      for (const [k, v] of req.headers) flat.push(k, v);
      const id = O.fetch(req.url, req.method, flat, req.mode, req.credentials, ...bodyWire(body));
      pending.set(id, { resolve, reject });
      if (signal) signal.addEventListener('abort', () => { if (pending.delete(id)) reject(signal.reason ?? new DOMException('The operation was aborted.', 'AbortError')); });
    });
  }
  global.fetch = (input, init) => startFetch(input, init || {});

  class AbortSignal extends EventTarget {
    constructor() { super(); this.aborted = false; this.reason = undefined; }
    throwIfAborted() { if (this.aborted) throw this.reason; }
    static abort(reason) { const c = new AbortController(); c.abort(reason); return c.signal; }
    static timeout(ms) { const c = new AbortController(); addTimer(() => c.abort(new DOMException('The operation timed out.', 'TimeoutError')), ms, false, [], false); return c.signal; }
    static any(signals) { const c = new AbortController(); for (const s of signals) { if (s.aborted) { c.abort(s.reason); break; } s.addEventListener('abort', () => c.abort(s.reason)); } return c.signal; }
  }
  Object.defineProperty(AbortSignal.prototype, 'onabort', {
    get() { const m = handlerProps.get(this); return (m && m.get('abort')) || null; },
    set(fn) { let m = handlerProps.get(this); if (!m) { m = new Map(); handlerProps.set(this, m); } m.set('abort', fn); },
  });
  class AbortController {
    constructor() { this.signal = new AbortSignal(); }
    abort(reason) {
      const s = this.signal;
      if (s.aborted) return;
      s.aborted = true;
      s.reason = reason === undefined ? new DOMException('The operation was aborted.', 'AbortError') : reason;
      dispatch(s, new Event('abort'));
    }
  }

  class XMLHttpRequestUpload extends EventTarget {}
  class XMLHttpRequest extends EventTarget {
    constructor() { super(); this.readyState = 0; this.status = 0; this.statusText = ''; this.responseText = ''; this.response = ''; this.responseType = ''; this.responseURL = ''; this._headers = new Headers(); this._req = new Headers(); this.withCredentials = false; this.timeout = 0; this.upload = new XMLHttpRequestUpload(); }
    open(method, url, async = true) { this._method = String(method).toUpperCase(); this._url = url; this._req = new Headers(); this._aborted = false; if (async === false) this._sync = true; this._set(1); }
    setRequestHeader(k, v) { this._req.append(k, v); }
    overrideMimeType() {}
    getResponseHeader(k) { return this._headers.get(k); }
    getAllResponseHeaders() { return [...this._headers].map(([k, v]) => k + ': ' + v).join('\r\n') + (this._headers._h.size ? '\r\n' : ''); }
    abort() { this._aborted = true; if (this._ctl) this._ctl.abort(); }
    _set(s) { this.readyState = s; this.dispatchEvent(new Event('readystatechange')); }
    send(body) {
      this._ctl = new AbortController();
      if (this._method === 'GET' || this._method === 'HEAD') body = null;
      if (body instanceof FormData) {
        const m = multipart(body._e);
        if (!this._req.has('content-type')) this._req.set('content-type', m.type);
        body = m.blob;
      }
      const all = body === undefined || body === null ? 0 : isBlob(body) ? body.size : (toBytes(body) || new TextEncoder().encode(String(body))).length;
      // How far it is isn't known on the way, only when it is through.
      const sent = (...types) => { if (all) for (const type of types) dispatch(this.upload, trusted(new ProgressEvent(type, type === 'error' || type === 'abort' ? {} : { lengthComputable: true, loaded: type === 'loadstart' ? 0 : all, total: all }))); };
      const init = { method: this._method, headers: this._req, body, credentials: this.withCredentials ? 'include' : 'same-origin', signal: this._ctl.signal };
      if (this.timeout > 0) addTimer(() => { if (this.readyState !== 4) { this._ctl.abort(); this._set(4); this.dispatchEvent(new ProgressEvent('timeout')); this.dispatchEvent(new ProgressEvent('loadend')); } }, this.timeout, false, [], false);
      this.dispatchEvent(new ProgressEvent('loadstart'));
      sent('loadstart');
      startFetch(this._url, init).then((r) => {
        if (this._aborted) return;
        sent('progress', 'load', 'loadend');
        this.status = r.status; this.statusText = r.statusText; this.responseURL = r.url; this._headers = r.headers;
        this._set(2);
        return r.bytes().then((bytes) => {
          const rt = this.responseType;
          const text = () => O.decodeUtf8(bytes);
          if (rt === '' || rt === 'text') this.responseText = text();
          this.response = rt === 'json' ? (() => { try { return JSON.parse(text()); } catch (_) { return null; } })()
            : rt === 'arraybuffer' ? bytes.buffer
            : rt === 'blob' ? new Blob([bytes], { type: r.headers.get('content-type') || '' })
            : rt === 'document' ? new DOMParser().parseFromString(text(), 'text/html') : this.responseText;
          this._set(4);
          this.dispatchEvent(new ProgressEvent('load'));
          this.dispatchEvent(new ProgressEvent('loadend'));
        });
      }, (e) => {
        sent(this._aborted ? 'abort' : 'error', 'loadend');
        if (this._aborted) { this._set(4); this.dispatchEvent(new ProgressEvent('abort')); this.dispatchEvent(new ProgressEvent('loadend')); return; }
        this._set(4); this.dispatchEvent(new ProgressEvent('error')); this.dispatchEvent(new ProgressEvent('loadend'));
      });
    }
  }
  for (const C of [XMLHttpRequest, XMLHttpRequestUpload]) for (const t of ['loadstart', 'load', 'error', 'loadend', 'readystatechange', 'abort', 'timeout', 'progress']) {
    if (C === XMLHttpRequestUpload && t === 'readystatechange') continue;
    Object.defineProperty(C.prototype, 'on' + t, Object.getOwnPropertyDescriptor(EventTarget.prototype, 'on' + t) || {
      get() { const m = handlerProps.get(this); return (m && m.get(t)) || null; },
      set(fn) { let m = handlerProps.get(this); if (!m) { m = new Map(); handlerProps.set(this, m); } m.set(t, fn); },
    });
  }
  XMLHttpRequest.UNSENT = 0; XMLHttpRequest.OPENED = 1; XMLHttpRequest.DONE = 4;

  // ---------------------------------------------------------------- canvas
  const canvasContexts = new WeakMap();
  // <canvas> 2D. The bitmap and rasterizing are native (per element); this keeps the
  // context state and the current path, already transformed to device space.
  const BLEND_OPS = ['source-over', 'source-in', 'source-out', 'source-atop', 'destination-over', 'destination-in', 'destination-out',
    'destination-atop', 'lighter', 'copy', 'xor', 'multiply', 'screen', 'overlay', 'darken', 'lighten', 'color-dodge', 'color-burn',
    'hard-light', 'soft-light', 'difference', 'exclusion', 'hue', 'saturation', 'color', 'luminosity'];
  class CanvasGradient {
    constructor(kind, coords) { this._kind = kind; this._coords = coords; this._stops = []; }
    addColorStop(offset, color) {
      offset = Number(offset);
      if (!(offset >= 0 && offset <= 1)) throw new DOMException('The provided value is outside the range [0, 1].', 'IndexSizeError');
      const c = O.cssColor(String(color));
      if (!c) throw new DOMException(`The value provided ('${color}') could not be parsed as a color.`, 'SyntaxError');
      this._stops.push([offset, ...c]);
      this._stops.sort((a, b) => a[0] - b[0]);
    }
  }
  // Whether a page may read a canvas is known where its pixels are, not here (canvas.rs).
  const unreadable = (what) => new DOMException(`Failed to execute '${what}': The canvas has been tainted by cross-origin data.`, 'SecurityError');
  // Pictures to draw: `__oxideBitmap()` of an element or ImageBitmap gives the number of its
  // pixels, their size, the size it is drawn in, and whether the number is only for the call
  // that follows. `null`: nothing to draw yet. (A method, as it may be another window's.)
  const drawn = (b, w, h) => (b ? { n: b[0], pw: b[1], ph: b[2], w: w ?? b[3], h: h ?? b[4], once: true } : null);
  const invalidState = (why) => new DOMException(why, 'InvalidStateError');
  const bitmapOf = (proto, get) => Object.defineProperty(proto, '__oxideBitmap', { value: get });
  bitmapOf(H.HTMLCanvasElement.prototype, function () {
    if (!this.width || !this.height) throw invalidState('The canvas has a width or height of 0.');
    return drawn(O.cvTake(this.__oxideId));
  });
  bitmapOf(H.HTMLImageElement.prototype, function () {
    const st = imgStates.get(this);
    if (!st || !st.done || !st.key) return null;
    if (!imageResult(this)) throw invalidState("The image is in the 'broken' state.");
    return drawn(O.cvPicture(st.key), naturalSize(this, 0), naturalSize(this, 1));
  });
  bitmapOf(H.HTMLVideoElement.prototype, function () { return mediaState(this).ready >= 2 ? drawn(O.cvVideo(this.__oxideId)) : null; });
  const pictureOf = (img, what) => {
    if (img && typeof img.__oxideBitmap === 'function') return img.__oxideBitmap();
    if (img && img.namespaceURI === 'http://www.w3.org/2000/svg') return null; // not yet
    throw new TypeError(`Failed to execute '${what}': The provided value is not an image source.`);
  };
  const letGo = (b) => { if (b.once) O.cvDrop(b.n, false); };
  const heldBitmaps = new FinalizationRegistry((n) => O.cvDrop(n, true));
  class CanvasPattern {
    constructor(token, n, scale, x, y) {
      if (token !== heldBitmaps) throw new TypeError('Illegal constructor');
      Object.defineProperties(this, { _n: { value: n }, _scale: { value: scale }, _repeat: { value: [x, y] }, _m: { value: [1, 0, 0, 1, 0, 0], writable: true } });
      heldBitmaps.register(this, n);
    }
    setTransform(t = {}) { this._m = matrixOf(t); }
  }
  class ImageBitmap {
    constructor(token, n, w, h) {
      if (token !== heldBitmaps) throw new TypeError('Illegal constructor');
      Object.defineProperty(this, '_b', { value: { n, w, h } });
      heldBitmaps.register(this, n, this);
    }
    get width() { return this._b.w; }
    get height() { return this._b.h; }
    close() {
      if (!this._b.n) return;
      heldBitmaps.unregister(this);
      O.cvDrop(this._b.n, true);
      this._b.n = this._b.w = this._b.h = 0;
    }
  }
  bitmapOf(ImageBitmap.prototype, function () {
    const { n, w, h } = this._b;
    if (!n) throw invalidState('The image source is detached.');
    return { n, pw: w, ph: h, w, h, once: false };
  });
  async function createImageBitmap(source, ...a) {
    if (a.length > 1 && a.length < 4) throw new TypeError("Failed to execute 'createImageBitmap': 2 to 3 arguments are not valid.");
    const opts = (a.length >= 4 ? a[4] : a[0]) || {};
    let b;
    if (source instanceof Blob) b = drawn(O.cvDecode(new Uint8Array(await source.arrayBuffer())));
    else if (source instanceof ImageData) b = drawn(O.cvData(new Uint8Array(source.data.buffer, source.data.byteOffset, source.data.byteLength), source.width, source.height));
    else {
      // (A canvas nothing was drawn on is transparent.)
      b = pictureOf(source, 'createImageBitmap');
      if (!b && source.tagName === 'CANVAS' && source.width * source.height <= 4096 * 4096) b = drawn(O.cvData(new Uint8Array(source.width * source.height * 4), source.width, source.height));
    }
    if (!b) throw invalidState('The source image could not be decoded.');
    try {
      const from = a.length >= 4 ? a.slice(0, 4).map((v) => Math.trunc(Number(v)) || 0) : [0, 0, b.w, b.h];
      if (!from[2] || !from[3]) throw new RangeError('The crop rect width or height is 0.');
      for (const k of ['resizeWidth', 'resizeHeight']) if (opts[k] !== undefined && !(Math.trunc(opts[k]) > 0)) throw invalidState(`The ${k} is 0.`);
      const [cw, ch] = [Math.abs(from[2]), Math.abs(from[3])];
      let w = Math.trunc(opts.resizeWidth ?? 0), h = Math.trunc(opts.resizeHeight ?? 0);
      if (w && !h) h = Math.ceil(ch * w / cw);
      else if (h && !w) w = Math.ceil(cw * h / ch);
      else if (!w) [w, h] = [Math.round(cw), Math.round(ch)];
      const n = O.cvKeep(b.n, b.w, b.h, from, w, h, opts.imageOrientation === 'flipY');
      if (n === null) throw invalidState('The ImageBitmap could not be allocated.');
      return new ImageBitmap(heldBitmaps, n, w, h);
    } finally { letGo(b); }
  }
  class ImageData {
    constructor(a, b, c) {
      if (a instanceof Uint8ClampedArray) { this.data = a; this.width = b >>> 0; this.height = c === undefined ? a.length / 4 / this.width : c >>> 0; }
      else { this.width = a >>> 0; this.height = b >>> 0; this.data = new Uint8ClampedArray(this.width * this.height * 4); }
      if (!this.width || !this.height) throw new DOMException('The source width is 0.', 'IndexSizeError');
      this.colorSpace = 'srgb';
    }
  }
  class TextMetrics {
    constructor(w, asc, desc, align) {
      this.width = w;
      const left = align === 'center' ? w / 2 : align === 'right' || align === 'end' ? w : 0;
      this.actualBoundingBoxLeft = left; this.actualBoundingBoxRight = w - left;
      this.actualBoundingBoxAscent = asc; this.actualBoundingBoxDescent = desc;
      this.fontBoundingBoxAscent = asc; this.fontBoundingBoxDescent = desc;
      this.emHeightAscent = asc; this.emHeightDescent = desc; this.alphabeticBaseline = 0;
    }
  }
  const mul = (m, n) => [m[0] * n[0] + m[2] * n[1], m[1] * n[0] + m[3] * n[1], m[0] * n[2] + m[2] * n[3], m[1] * n[2] + m[3] * n[3],
    m[0] * n[4] + m[2] * n[5] + m[4], m[1] * n[4] + m[3] * n[5] + m[5]];
  const matrixOf = (t) => {
    const v = [t.a ?? t.m11 ?? 1, t.b ?? t.m12 ?? 0, t.c ?? t.m21 ?? 0, t.d ?? t.m22 ?? 1, t.e ?? t.m41 ?? 0, t.f ?? t.m42 ?? 0].map(Number);
    return v.every(Number.isFinite) ? v : [1, 0, 0, 1, 0, 0];
  };
  const ALIGN = { start: 0, left: 0, center: 1, end: 2, right: 2 };
  const BASELINE = { alphabetic: 0, ideographic: 3, top: 1, middle: 2, bottom: 3, hanging: 4 };
  class CanvasRenderingContext2D {
    constructor(canvas) {
      Object.defineProperty(this, 'canvas', { value: canvas });
      Object.defineProperty(this, '_id', { value: canvas.__oxideId });
      this._reset();
    }
    _reset() {
      this._s = { fillStyle: '#000000', strokeStyle: '#000000', lineWidth: 1, lineCap: 'butt', lineJoin: 'miter', miterLimit: 10,
        font: '10px sans-serif', textAlign: 'start', textBaseline: 'alphabetic', globalAlpha: 1, globalCompositeOperation: 'source-over',
        m: [1, 0, 0, 1, 0, 0], dash: [], dashOffset: 0, shadowBlur: 0, shadowColor: 'rgba(0, 0, 0, 0)', shadowOffsetX: 0, shadowOffsetY: 0,
        imageSmoothingEnabled: true, filter: 'none', direction: 'inherit', letterSpacing: '0px' };
      this._stack = [];
      this._path = [];
      this._cur = null; // current point, user space
      this._start = null;
      O.cvReset(this._id, this.canvas.width, this.canvas.height);
    }
    _pt(x, y) { const m = this._s.m; return [m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5]]; }
    _paint(style) {
      const s = this._s;
      const head = [BLEND_OPS.indexOf(s.globalCompositeOperation), s.globalAlpha];
      if (style instanceof CanvasGradient) {
        const stops = [style._stops.length, ...style._stops.flat()];
        const c = style._coords;
        if (style._kind === 'linear') return [1, ...head, ...this._pt(c[0], c[1]), ...this._pt(c[2], c[3]), ...stops];
        if (style._kind === 'radial') {
          const k = Math.sqrt(Math.abs(s.m[0] * s.m[3] - s.m[1] * s.m[2]));
          return [2, ...head, ...this._pt(c[0], c[1]), c[2] * k, ...this._pt(c[3], c[4]), c[5] * k, ...stops];
        }
        const last = style._stops[style._stops.length - 1];
        return last ? [0, ...head, last[1], last[2], last[3], last[4]] : [0, ...head, 0, 0, 0, 0];
      }
      if (style instanceof CanvasPattern) {
        const [x, y] = style._scale;
        return [3, ...head, style._n, ...style._repeat, +s.imageSmoothingEnabled, ...mul(mul(s.m, style._m), [x, 0, 0, y, 0, 0])];
      }
      const c = O.cssColor(String(style)) || [0, 0, 0, 1];
      return [0, ...head, ...c];
    }
    _shadow() {
      const s = this._s;
      if (!s.shadowBlur && !s.shadowOffsetX && !s.shadowOffsetY) return [];
      return [...(O.cssColor(s.shadowColor) || [0, 0, 0, 0]), s.shadowBlur, s.shadowOffsetX, s.shadowOffsetY];
    }
    // ---- state
    save() { this._stack.push({ ...this._s, m: this._s.m.slice(), dash: this._s.dash.slice() }); O.cvSave(this._id); }
    restore() { const s = this._stack.pop(); if (s) { this._s = s; O.cvRestore(this._id); } }
    reset() { this._reset(); }
    // ---- transforms
    transform(a, b, c, d, e, f) { const v = [a, b, c, d, e, f].map(Number); if (v.every(Number.isFinite)) this._s.m = mul(this._s.m, v); }
    setTransform(a, b, c, d, e, f) {
      if (a && typeof a === 'object') { this._s.m = matrixOf(a); return; }
      if (a === undefined) { this._s.m = [1, 0, 0, 1, 0, 0]; return; }
      const v = [a, b, c, d, e, f].map(Number); if (v.every(Number.isFinite)) this._s.m = v;
    }
    resetTransform() { this._s.m = [1, 0, 0, 1, 0, 0]; }
    getTransform() { const [a, b, c, d, e, f] = this._s.m; return { a, b, c, d, e, f, m11: a, m12: b, m21: c, m22: d, m41: e, m42: f, is2D: true, isIdentity: a === 1 && b === 0 && c === 0 && d === 1 && e === 0 && f === 0 }; }
    translate(x, y) { this.transform(1, 0, 0, 1, x, y); }
    scale(x, y) { this.transform(x, 0, 0, y, 0, 0); }
    rotate(r) { const c = Math.cos(r), s = Math.sin(r); this.transform(c, s, -s, c, 0, 0); }
    // ---- paths (device space)
    beginPath() { this._path = []; this._cur = null; this._start = null; }
    moveTo(x, y) { x = +x; y = +y; if (!isFinite(x) || !isFinite(y)) return; this._path.push(0, ...this._pt(x, y)); this._cur = [x, y]; this._start = [x, y]; }
    lineTo(x, y) { x = +x; y = +y; if (!isFinite(x) || !isFinite(y)) return; if (!this._cur) return this.moveTo(x, y); this._path.push(1, ...this._pt(x, y)); this._cur = [x, y]; }
    quadraticCurveTo(cx, cy, x, y) { if (!this._cur) this.moveTo(cx, cy); this._path.push(2, ...this._pt(+cx, +cy), ...this._pt(+x, +y)); this._cur = [+x, +y]; }
    bezierCurveTo(c1x, c1y, c2x, c2y, x, y) { if (!this._cur) this.moveTo(c1x, c1y); this._path.push(3, ...this._pt(+c1x, +c1y), ...this._pt(+c2x, +c2y), ...this._pt(+x, +y)); this._cur = [+x, +y]; }
    closePath() { if (this._cur) { this._path.push(4); this._cur = this._start; } }
    rect(x, y, w, h) { this.moveTo(x, y); this.lineTo(+x + +w, y); this.lineTo(+x + +w, +y + +h); this.lineTo(x, +y + +h); this.closePath(); }
    roundRect(x, y, w, h, radii = 0) {
      const r = Math.min(Math.abs(Array.isArray(radii) ? Number(radii[0] ?? 0) : Number(radii?.x ?? radii) || 0), Math.abs(w) / 2, Math.abs(h) / 2);
      if (!r) return this.rect(x, y, w, h);
      x = +x; y = +y;
      this.moveTo(x + r, y); this.arcTo(x + w, y, x + w, y + h, r); this.arcTo(x + w, y + h, x, y + h, r);
      this.arcTo(x, y + h, x, y, r); this.arcTo(x, y, x + w, y, r); this.closePath();
    }
    ellipse(x, y, rx, ry, rot, a0, a1, ccw = false) {
      if (rx < 0 || ry < 0) throw new DOMException('The radius provided is negative.', 'IndexSizeError');
      let sweep = a1 - a0;
      const full = Math.PI * 2;
      if (!ccw && sweep < 0) sweep = (sweep % full) + full;
      if (ccw && sweep > 0) sweep = (sweep % full) - full;
      if (Math.abs(a1 - a0) >= full) sweep = ccw ? -full : full;
      const cr = Math.cos(rot), sr = Math.sin(rot);
      const at = (t) => [x + rx * Math.cos(t) * cr - ry * Math.sin(t) * sr, y + rx * Math.cos(t) * sr + ry * Math.sin(t) * cr];
      const p0 = at(a0);
      if (this._cur) this.lineTo(p0[0], p0[1]); else this.moveTo(p0[0], p0[1]);
      // Cubic Béziers of at most a quarter turn each.
      const n = Math.max(1, Math.ceil(Math.abs(sweep) / (Math.PI / 2)));
      const step = sweep / n, k = (4 / 3) * Math.tan(step / 4);
      for (let i = 0; i < n; i++) {
        const t0 = a0 + i * step, t1 = t0 + step;
        const d = (t) => [-rx * Math.sin(t) * cr - ry * Math.cos(t) * sr, -rx * Math.sin(t) * sr + ry * Math.cos(t) * cr];
        const [p, q] = [at(t0), at(t1)], [d0, d1] = [d(t0), d(t1)];
        this.bezierCurveTo(p[0] + k * d0[0], p[1] + k * d0[1], q[0] - k * d1[0], q[1] - k * d1[1], q[0], q[1]);
      }
    }
    arc(x, y, r, a0, a1, ccw = false) { this.ellipse(x, y, r, r, 0, a0, a1, ccw); }
    arcTo(x1, y1, x2, y2, r) {
      x1 = +x1; y1 = +y1; x2 = +x2; y2 = +y2; r = +r;
      if (r < 0) throw new DOMException('The radius provided is negative.', 'IndexSizeError');
      if (!this._cur) this.moveTo(x1, y1);
      const [x0, y0] = this._cur;
      const v1 = [x0 - x1, y0 - y1], v2 = [x2 - x1, y2 - y1];
      const l1 = Math.hypot(...v1), l2 = Math.hypot(...v2);
      const cross = v1[0] * v2[1] - v1[1] * v2[0];
      if (!r || !l1 || !l2 || Math.abs(cross) < 1e-9) return this.lineTo(x1, y1);
      const ang = Math.acos(Math.max(-1, Math.min(1, (v1[0] * v2[0] + v1[1] * v2[1]) / (l1 * l2))));
      const t = r / Math.tan(ang / 2);
      const p1 = [x1 + (v1[0] / l1) * t, y1 + (v1[1] / l1) * t], p2 = [x1 + (v2[0] / l2) * t, y1 + (v2[1] / l2) * t];
      const bis = [v1[0] / l1 + v2[0] / l2, v1[1] / l1 + v2[1] / l2], bl = Math.hypot(...bis);
      const dist = r / Math.sin(ang / 2);
      const c = [x1 + (bis[0] / bl) * dist, y1 + (bis[1] / bl) * dist];
      this.lineTo(p1[0], p1[1]);
      this.arc(c[0], c[1], r, Math.atan2(p1[1] - c[1], p1[0] - c[0]), Math.atan2(p2[1] - c[1], p2[0] - c[0]), cross > 0);
    }
    _rectPath(x, y, w, h) { const p = [this._pt(x, y), this._pt(x + w, y), this._pt(x + w, y + h), this._pt(x, y + h)]; return [0, ...p[0], 1, ...p[1], 1, ...p[2], 1, ...p[3], 4]; }
    _rule(r) { return r === 'evenodd'; }
    _pathArg(a) { return a instanceof Path2D ? a._toDevice(this._s.m) : this._path; }
    fill(a, b) { const rule = typeof a === 'string' ? a : b; O.cvFill(this._id, this._pathArg(a), this._paint(this._s.fillStyle), this._rule(rule), this._shadow()); }
    _strokeWith(path) {
      const s = this._s, k = Math.sqrt(Math.abs(s.m[0] * s.m[3] - s.m[1] * s.m[2]));
      O.cvStroke(this._id, path, this._paint(s.strokeStyle), s.lineWidth * k, ['butt', 'round', 'square'].indexOf(s.lineCap),
        ['miter', 'round', 'bevel'].indexOf(s.lineJoin), s.miterLimit, s.dash.map((d) => d * k), s.dashOffset * k, this._shadow());
    }
    stroke(a) { this._strokeWith(this._pathArg(a)); }
    clip(a, b) { const rule = typeof a === 'string' ? a : b; O.cvClip(this._id, this._pathArg(a), this._rule(rule)); }
    isPointInPath() { return false; }
    isPointInStroke() { return false; }
    fillRect(x, y, w, h) { O.cvFill(this._id, this._rectPath(+x, +y, +w, +h), this._paint(this._s.fillStyle), false, this._shadow()); }
    strokeRect(x, y, w, h) { this._strokeWith(this._rectPath(+x, +y, +w, +h)); }
    clearRect(x, y, w, h) { O.cvClear(this._id, this._rectPath(+x, +y, +w, +h)); }
    // ---- text
    _text(t, x, y, max, stroke) {
      const s = this._s;
      O.cvText(this._id, String(t), +x, +y, s.font, ALIGN[s.textAlign] ?? 0, BASELINE[s.textBaseline] ?? 0, max === undefined ? -1 : +max,
        s.m, this._paint(stroke ? s.strokeStyle : s.fillStyle), stroke, s.lineWidth, this._shadow());
    }
    fillText(t, x, y, max) { this._text(t, x, y, max, false); }
    strokeText(t, x, y, max) { this._text(t, x, y, max, true); }
    measureText(t) { const [w, a, d] = O.cvMeasure(this._s.font, String(t)); return new TextMetrics(w, a, d, this._s.textAlign); }
    // ---- pixels
    createImageData(w, h) { return w instanceof ImageData ? new ImageData(w.width, w.height) : new ImageData(Math.abs(w), Math.abs(h)); }
    getImageData(x, y, w, h) {
      if (!w || !h) throw new DOMException('The source width or height is 0.', 'IndexSizeError');
      const bytes = O.cvGet(this._id, Math.floor(x), Math.floor(y), Math.abs(w), Math.abs(h));
      if (bytes === null) throw unreadable('getImageData');
      return new ImageData(new Uint8ClampedArray(bytes.buffer), Math.abs(w), Math.abs(h));
    }
    putImageData(img, x, y) { O.cvPut(this._id, new Uint8Array(img.data.buffer, img.data.byteOffset, img.data.byteLength), img.width, img.height, Math.floor(x), Math.floor(y)); }
    drawImage(img, ...a) {
      if (![2, 4, 8].includes(a.length)) throw new TypeError("Failed to execute 'drawImage': Valid arities are: [3, 5, 9].");
      a = a.map(Number);
      const b = pictureOf(img, 'drawImage');
      if (!b) return;
      try {
        if (!a.every(Number.isFinite)) return;
        const from = a.length === 8 ? a.slice(0, 4) : [0, 0, b.w, b.h];
        const to = a.length === 8 ? a.slice(4) : [a[0], a[1], a[2] ?? b.w, a[3] ?? b.h];
        const s = this._s;
        O.cvDraw(this._id, b.n, b.w, b.h, from, to, s.m, s.globalAlpha, BLEND_OPS.indexOf(s.globalCompositeOperation), s.imageSmoothingEnabled, this._shadow());
      } finally { letGo(b); }
    }
    // ---- styles
    setLineDash(d) { const v = Array.from(d, Number); if (v.every((x) => isFinite(x) && x >= 0)) this._s.dash = v; }
    getLineDash() { return this._s.dash.slice(); }
    createLinearGradient(x0, y0, x1, y1) { return new CanvasGradient('linear', [x0, y0, x1, y1].map(Number)); }
    createRadialGradient(x0, y0, r0, x1, y1, r1) {
      if (r0 < 0 || r1 < 0) throw new DOMException('The radius provided is negative.', 'IndexSizeError');
      return new CanvasGradient('radial', [x0, y0, r0, x1, y1, r1].map(Number));
    }
    createConicGradient() { return new CanvasGradient('conic', []); }
    createPattern(img, repeat) {
      const how = { '': [1, 1], repeat: [1, 1], 'repeat-x': [1, 0], 'repeat-y': [0, 1], 'no-repeat': [0, 0] };
      const kind = repeat === null ? '' : String(repeat);
      if (!Object.hasOwn(how, kind)) throw new DOMException(`The provided type ('${kind}') is not one of 'repeat', 'no-repeat', 'repeat-x', or 'repeat-y'.`, 'SyntaxError');
      const b = pictureOf(img, 'createPattern');
      if (!b) return null;
      try {
        const n = O.cvPattern(b.n);
        return n === null ? null : new CanvasPattern(heldBitmaps, n, [b.w / b.pw, b.h / b.ph], ...how[kind]);
      } finally { letGo(b); }
    }
    getContextAttributes() { return { alpha: true, colorSpace: 'srgb', desynchronized: false, willReadFrequently: false }; }
    isContextLost() { return false; }
  }
  for (const k of ['fillStyle', 'strokeStyle']) {
    Object.defineProperty(CanvasRenderingContext2D.prototype, k, {
      get() { return this._s[k]; },
      set(v) { if (v instanceof CanvasGradient || v instanceof CanvasPattern) this._s[k] = v; else if (O.cssColor(String(v))) this._s[k] = String(v); },
    });
  }
  const numericProps = { lineWidth: (v) => v > 0, miterLimit: (v) => v > 0, globalAlpha: (v) => v >= 0 && v <= 1, lineDashOffset: () => true,
    shadowBlur: (v) => v >= 0, shadowOffsetX: () => true, shadowOffsetY: () => true };
  for (const [k, ok] of Object.entries(numericProps)) {
    const key = k === 'lineDashOffset' ? 'dashOffset' : k;
    Object.defineProperty(CanvasRenderingContext2D.prototype, k, {
      get() { return this._s[key]; },
      set(v) { v = Number(v); if (isFinite(v) && ok(v)) this._s[key] = v; },
    });
  }
  const enumProps = { lineCap: ['butt', 'round', 'square'], lineJoin: ['miter', 'round', 'bevel'], textAlign: Object.keys(ALIGN),
    textBaseline: Object.keys(BASELINE), globalCompositeOperation: BLEND_OPS, direction: ['ltr', 'rtl', 'inherit'] };
  for (const [k, values] of Object.entries(enumProps)) {
    Object.defineProperty(CanvasRenderingContext2D.prototype, k, { get() { return this._s[k]; }, set(v) { if (values.includes(String(v))) this._s[k] = String(v); } });
  }
  for (const k of ['font', 'imageSmoothingEnabled', 'filter', 'letterSpacing', 'imageSmoothingQuality']) {
    Object.defineProperty(CanvasRenderingContext2D.prototype, k, { get() { return this._s[k]; }, set(v) { this._s[k] = k === 'imageSmoothingEnabled' ? !!v : String(v); } });
  }
  Object.defineProperty(CanvasRenderingContext2D.prototype, 'shadowColor', { get() { return this._s.shadowColor; }, set(v) { if (O.cssColor(String(v))) this._s.shadowColor = String(v); } });
  // Path2D: commands in user space, transformed when they're used.
  class Path2D {
    constructor(p) { this._ops = p instanceof Path2D ? p._ops.slice() : []; }
    _toDevice(m) {
      const ctx = Object.create(CanvasRenderingContext2D.prototype);
      ctx._s = { m }; ctx._path = []; ctx._cur = null; ctx._start = null;
      for (const [op, args] of this._ops) CanvasRenderingContext2D.prototype[op].apply(ctx, args);
      return ctx._path;
    }
    addPath(p) { if (p instanceof Path2D) this._ops.push(...p._ops); }
  }
  for (const op of ['moveTo', 'lineTo', 'quadraticCurveTo', 'bezierCurveTo', 'closePath', 'rect', 'roundRect', 'ellipse', 'arc', 'arcTo'])
    Path2D.prototype[op] = function (...args) { this._ops.push([op, args]); };
  function canvas2d(canvas) { return new CanvasRenderingContext2D(canvas); }
  // Setting a canvas's width or height clears it and its context state.
  {
    const set = O.setAttr;
    O.setAttr = function (id, name, value) {
      const r = set.call(O, id, name, value);
      const n = String(name).toLowerCase();
      const el = cache.get(id);
      if ((n === 'width' || n === 'height') && el && canvasContexts.has(el)) canvasContexts.get(el)._reset();
      return r;
    };
  }

  // Nodes of other windows are watched by an observer of theirs, which tells this one's
  // callback.
  function observeForeign(observer, kind, target, ...options) {
    const from = foreign(target);
    if (!from) return false;
    if (!observer._others) Object.defineProperty(observer, '_others', { value: new Map() });
    let other = observer._others.get(from);
    if (!other) {
      other = new from.observers[kind]((entries) => observer._cb.call(observer, entries, observer), observer);
      observer._others.set(from, other);
    }
    other.observe(target, ...options);
    return true;
  }
  const others = (observer) => (observer._others ? [...observer._others.values()] : []);
  // ---------------------------------------------------------------- MutationObserver
  const mutationObservers = new Set();
  class MutationRecord {}
  class MutationObserver {
    constructor(cb) {
      if (typeof cb !== 'function') throw new TypeError('MutationObserver: callback is not a function');
      Object.defineProperty(this, '_cb', { value: cb });
      Object.defineProperty(this, '_targets', { value: new Map() });
      Object.defineProperty(this, '_queue', { value: [], writable: true });
    }
    observe(target, opts = {}) {
      if (!target || typeof target.__oxideId !== 'number') throw new TypeError('MutationObserver.observe: target is not a Node');
      if (observeForeign(this, 'MutationObserver', target, opts)) return;
      const o = { ...opts };
      if (o.attributeOldValue || o.attributeFilter) o.attributes = o.attributes ?? true;
      if (o.characterDataOldValue) o.characterData = o.characterData ?? true;
      if (!o.childList && !o.attributes && !o.characterData) throw new TypeError('MutationObserver.observe: nothing to observe');
      this._targets.set(target.__oxideId, o);
      mutationObservers.add(this);
      O.setObserving(true);
    }
    disconnect() {
      for (const o of others(this)) o.disconnect();
      this._targets.clear();
      this._queue = [];
      mutationObservers.delete(this);
      if (mutationObservers.size === 0) O.setObserving(false);
    }
    takeRecords() { const q = this._queue; this._queue = []; return q; }
  }
  global.__oxide_deliverMutations = () => {
    const raw = O.takeMutations();
    if (!mutationObservers.size) return;
    // `chain`: the target's inclusive ancestors when the change happened, so `subtree`
    // observers see changes to nodes removed before delivery.
    for (const [type, target, added, removed, attributeName, oldValue, prev, next, chain] of raw) {
      for (const mo of mutationObservers) {
        let opts = null;
        for (const n of chain) {
          const o = mo._targets.get(n);
          if (o && (n === target || o.subtree)) { opts = o; break; }
        }
        if (!opts) continue;
        if (type === 'childList' && !opts.childList) continue;
        if (type === 'characterData' && !opts.characterData) continue;
        if (type === 'attributes' && (!opts.attributes || (opts.attributeFilter && !opts.attributeFilter.includes(attributeName)))) continue;
        const r = Object.create(MutationRecord.prototype);
        Object.assign(r, {
          type, target: wrap(target), addedNodes: wrapAll(added), removedNodes: wrapAll(removed),
          previousSibling: prev === null ? null : wrap(prev), nextSibling: next === null ? null : wrap(next),
          attributeName, attributeNamespace: null,
          oldValue: (type === 'attributes' && opts.attributeOldValue) || (type === 'characterData' && opts.characterDataOldValue) ? oldValue : null,
        });
        mo._queue.push(r);
      }
    }
    for (const mo of [...mutationObservers]) {
      if (!mo._queue.length) continue;
      const q = mo.takeRecords();
      try { mo._cb.call(mo, q, mo); } catch (e) { reportError(e); }
    }
  };

  // ---------------------------------------------------------------- traversal
  const NodeFilter = {
    FILTER_ACCEPT: 1, FILTER_REJECT: 2, FILTER_SKIP: 3,
    SHOW_ALL: 0xffffffff, SHOW_ELEMENT: 0x1, SHOW_ATTRIBUTE: 0x2, SHOW_TEXT: 0x4, SHOW_CDATA_SECTION: 0x8,
    SHOW_PROCESSING_INSTRUCTION: 0x40, SHOW_COMMENT: 0x80, SHOW_DOCUMENT: 0x100, SHOW_DOCUMENT_TYPE: 0x200, SHOW_DOCUMENT_FRAGMENT: 0x400,
  };
  function filterNode(w, node) {
    if (!(w.whatToShow & (1 << (node.nodeType - 1)))) return NodeFilter.FILTER_SKIP;
    const f = w.filter;
    if (!f) return NodeFilter.FILTER_ACCEPT;
    return typeof f === 'function' ? f(node) : f.acceptNode(node);
  }
  class TreeWalker {
    constructor(root, whatToShow, filter) { this.root = root; this.whatToShow = whatToShow >>> 0; this.filter = filter || null; this.currentNode = root; }
    parentNode() {
      for (let n = this.currentNode; n && n !== this.root;) {
        n = n.parentNode;
        if (n && filterNode(this, n) === NodeFilter.FILTER_ACCEPT) return (this.currentNode = n);
      }
      return null;
    }
    _child(first) {
      let n = first ? this.currentNode.firstChild : this.currentNode.lastChild;
      while (n) {
        const r = filterNode(this, n);
        if (r === NodeFilter.FILTER_ACCEPT) return (this.currentNode = n);
        if (r === NodeFilter.FILTER_SKIP) { const c = first ? n.firstChild : n.lastChild; if (c) { n = c; continue; } }
        while (n) {
          const s = first ? n.nextSibling : n.previousSibling;
          if (s) { n = s; break; }
          const p = n.parentNode;
          if (!p || p === this.root || p === this.currentNode) return null;
          n = p;
        }
      }
      return null;
    }
    firstChild() { return this._child(true); }
    lastChild() { return this._child(false); }
    _sibling(next) {
      let n = this.currentNode;
      if (n === this.root) return null;
      for (;;) {
        let s = next ? n.nextSibling : n.previousSibling;
        while (s) {
          n = s;
          const r = filterNode(this, n);
          if (r === NodeFilter.FILTER_ACCEPT) return (this.currentNode = n);
          s = next ? n.firstChild : n.lastChild;
          if (r === NodeFilter.FILTER_REJECT || !s) s = next ? n.nextSibling : n.previousSibling;
        }
        n = n.parentNode;
        if (!n || n === this.root || filterNode(this, n) === NodeFilter.FILTER_ACCEPT) return null;
      }
    }
    nextSibling() { return this._sibling(true); }
    previousSibling() { return this._sibling(false); }
    nextNode() {
      let n = this.currentNode;
      for (;;) {
        let r = NodeFilter.FILTER_ACCEPT;
        while (r !== NodeFilter.FILTER_REJECT && n.firstChild) {
          n = n.firstChild;
          r = filterNode(this, n);
          if (r === NodeFilter.FILTER_ACCEPT) return (this.currentNode = n);
        }
        let s = null;
        for (let t = n; t; t = t.parentNode) {
          if (t === this.root) return null;
          if ((s = t.nextSibling)) break;
        }
        if (!s) return null;
        n = s;
        r = filterNode(this, n);
        if (r === NodeFilter.FILTER_ACCEPT) return (this.currentNode = n);
        if (r === NodeFilter.FILTER_REJECT) {
          // Skip the rejected subtree: continue from its next sibling.
          for (;;) {
            let t = n, nx = null;
            for (; t; t = t.parentNode) { if (t === this.root) return null; if ((nx = t.nextSibling)) break; }
            if (!nx) return null;
            n = nx;
            const rr = filterNode(this, n);
            if (rr === NodeFilter.FILTER_ACCEPT) return (this.currentNode = n);
            if (rr === NodeFilter.FILTER_SKIP) break;
          }
        }
      }
    }
    previousNode() {
      let n = this.currentNode;
      while (n !== this.root) {
        let s = n.previousSibling;
        while (s) {
          n = s;
          let r = filterNode(this, n);
          while (r !== NodeFilter.FILTER_REJECT && n.lastChild) { n = n.lastChild; r = filterNode(this, n); }
          if (r === NodeFilter.FILTER_ACCEPT) return (this.currentNode = n);
          s = n.previousSibling;
        }
        if (n === this.root || !n.parentNode) return null;
        n = n.parentNode;
        if (filterNode(this, n) === NodeFilter.FILTER_ACCEPT) return (this.currentNode = n);
      }
      return null;
    }
  }
  class NodeIterator {
    constructor(root, whatToShow, filter) { this.root = root; this.whatToShow = whatToShow >>> 0; this.filter = filter || null; this.referenceNode = root; this.pointerBeforeReferenceNode = true; }
    nextNode() {
      // Document order over all node types: walk with a TreeWalker that accepts everything.
      const w = new TreeWalker(this.root, NodeFilter.SHOW_ALL, null);
      w.currentNode = this.referenceNode;
      let n = this.pointerBeforeReferenceNode ? this.referenceNode : w.nextNode();
      this.pointerBeforeReferenceNode = false;
      while (n) {
        this.referenceNode = n;
        if (filterNode(this, n) === NodeFilter.FILTER_ACCEPT) return n;
        n = w.nextNode();
      }
      return null;
    }
    previousNode() {
      const w = new TreeWalker(this.root, NodeFilter.SHOW_ALL, null);
      w.currentNode = this.referenceNode;
      let n = !this.pointerBeforeReferenceNode ? this.referenceNode : w.previousNode();
      this.pointerBeforeReferenceNode = true;
      while (n) {
        this.referenceNode = n;
        if (filterNode(this, n) === NodeFilter.FILTER_ACCEPT) return n;
        n = w.previousNode();
      }
      return null;
    }
    detach() {}
  }
  Document.prototype.createTreeWalker = function (root, whatToShow = NodeFilter.SHOW_ALL, filter = null) { return new TreeWalker(root, whatToShow, filter); };
  Document.prototype.createNodeIterator = function (root, whatToShow = NodeFilter.SHOW_ALL, filter = null) { return new NodeIterator(root, whatToShow, filter); };

  // ---------------------------------------------------------------- shadow DOM
  // A shadow root is a stand-in element with no parent, linked to its host by the
  // native document; selectors and tree walks from the document never reach into it.
  const shadowModes = new Map(); // shadow root id -> 'open' | 'closed'
  // One from the page's HTML says its mode itself.
  const shadowMode = (id) => shadowModes.get(id) || O.getAttr(id, 'shadowrootmode') || 'open';
  const isShadowRoot = (t) => typeof t.__oxideId === 'number' && O.parent(t.__oxideId) === null && O.shadowHost(t.__oxideId) !== null;
  class ShadowRoot extends DocumentFragment {
    get innerHTML() { return O.innerHTML(this.__oxideId); }
    set innerHTML(v) { O.setInnerHTML(this.__oxideId, String(v)); }
    get host() { return wrap(O.shadowHost(this.__oxideId)); }
    get mode() { return shadowMode(this.__oxideId); }
    get delegatesFocus() { return false; }
    get slotAssignment() { return 'named'; }
    get activeElement() { return null; }
    elementFromPoint(x, y) { return elementsAt(this, x, y)[0] || null; }
    elementsFromPoint(x, y) { return elementsAt(this, x, y); }
    getElementById(id) { return this.querySelector('[id="' + String(id).replace(/["\\]/g, '\\$&') + '"]'); }
  }
  Element.prototype.attachShadow = function (init) {
    const id = O.attachShadow(this.__oxideId);
    if (id === null) throw new DOMException('This element does not support attachShadow', 'NotSupportedError');
    shadowModes.set(id, init && init.mode === 'closed' ? 'closed' : 'open');
    return wrap(id);
  };
  Object.defineProperty(Element.prototype, 'shadowRoot', {
    get() { const r = O.shadowRoot(this.__oxideId); return r === null || shadowMode(r) === 'closed' ? null : wrap(r); },
    configurable: true,
  });
  Object.defineProperty(Node.prototype, 'assignedSlot', { get() { return wrap(O.assignedSlot(this.__oxideId)); }, configurable: true });
  Object.defineProperty(Element.prototype, 'slot', {
    get() { return this.getAttribute('slot') || ''; },
    set(v) { this.setAttribute('slot', String(v)); },
    configurable: true,
  });
  H.HTMLSlotElement.prototype.assignedNodes = function (opts) {
    const own = [...wrapAll(O.assignedNodes(this.__oxideId))];
    if (!(opts && opts.flatten)) return own;
    const list = own.length ? own : [...this.childNodes];
    return list.flatMap((n) => (n.nodeType === 1 && n.localName === 'slot' ? n.assignedNodes(opts) : [n]));
  };
  H.HTMLSlotElement.prototype.assignedElements = function (opts) { return this.assignedNodes(opts).filter((n) => n.nodeType === 1); };
  Node.prototype.getRootNode = function (opts) {
    let n = this;
    for (let p = O.parent(n.__oxideId); p !== null; p = O.parent(n.__oxideId)) n = wrap(p);
    if (opts && opts.composed) {
      const h = O.shadowHost(n.__oxideId);
      if (h !== null) return wrap(h).getRootNode(opts);
    }
    return n;
  };

  // ---------------------------------------------------------------- custom elements
  const ceRegistry = new Map(); // name -> { name, ctor, observed }
  const ceByCtor = new Map();   // constructor -> definition
  const ceWaiting = new Map();  // name -> [resolve]
  const ceState = new WeakMap(); // element -> 'upgrading' | 'upgraded' | 'failed'
  const ceQueues = new Map();   // element -> its reactions still to run, oldest first
  let ceUpgrading = null;       // the element an upgrade's constructor must return
  const ceReserved = ['annotation-xml', 'color-profile', 'font-face', 'font-face-src', 'font-face-uri', 'font-face-format', 'font-face-name', 'missing-glyph'];
  const validCEName = (n) => /^[a-z][a-z0-9._\u00b7\u00c0-\uffff-]*-[a-z0-9._\u00b7\u00c0-\uffff-]*$/.test(n) && !ceReserved.includes(n);

  // `class X extends HTMLElement`: `super()` lands here. During an upgrade it returns
  // the existing element; for `new X()` it creates one.
  function HTMLElement() {
    const def = ceByCtor.get(new.target);
    if (!def) throw new TypeError('Illegal constructor');
    let el = ceUpgrading;
    ceUpgrading = null;
    if (!el) {
      el = wrap(O.createElement(def.name));
      ceState.set(el, 'upgraded');
    }
    Object.setPrototypeOf(el, new.target.prototype);
    return el;
  }

  function ceCall(el, name, ...args) {
    const f = el[name];
    if (typeof f === 'function') {
      try { f.apply(el, args); } catch (e) { reportError(e); }
    }
  }

  // Each element has its own reaction queue (HTML, "custom element reactions"). A callback
  // that changes the tree again runs what its change queued before it goes on, starting
  // with what the element still had waiting: each reaction runs once, in order.
  function ceEnqueue(el, ...reaction) {
    const q = ceQueues.get(el);
    if (q) q.push(reaction); else ceQueues.set(el, [reaction]);
  }
  function ceRun(el) {
    for (let q; (q = ceQueues.get(el)) !== undefined;) {
      const [name, ...args] = q.shift();
      if (!q.length) ceQueues.delete(el);
      if (name === 'upgrade') ceUpgrade(el); else ceCall(el, name, ...args);
    }
  }

  function ceUpgrade(el) {
    if (ceState.has(el)) return;
    const def = ceRegistry.get(el.localName);
    if (!def) return;
    ceState.set(el, 'upgrading');
    for (const a of el.getAttributeNames()) {
      if (def.observed.includes(a)) ceEnqueue(el, 'attributeChangedCallback', a, null, O.getAttr(el.__oxideId, a));
    }
    if (el.isConnected) ceEnqueue(el, 'connectedCallback');
    ceUpgrading = el;
    try {
      const r = new def.ctor();
      if (r !== el) throw new TypeError('A custom element constructor must not return another object');
    } catch (e) {
      ceUpgrading = null;
      ceQueues.delete(el);
      ceState.set(el, 'failed');
      reportError(e);
      return;
    }
    ceUpgrading = null;
    ceState.set(el, 'upgraded');
    ceRun(el);
  }

  // Upgrades what is defined in a tree, in tree order.
  function ceUpgradeTree(root) {
    for (const id of [root.__oxideId, ...O.elementsNamed('-', root.__oxideId)]) {
      const el = wrap(id);
      if (ceRegistry.has(el.localName)) ceUpgrade(el);
    }
  }

  // Connection changes recorded by the DOM natives, in order.
  function ceFlush() {
    if (!ceRegistry.size) { O.takeCeReactions(); return; }
    const due = [];
    for (const [id, connected] of O.takeCeReactions()) {
      const el = wrap(id);
      if (!ceRegistry.has(el.localName)) continue;
      const state = ceState.get(el);
      if (state === 'upgraded') ceEnqueue(el, connected ? 'connectedCallback' : 'disconnectedCallback');
      else if (state === undefined && connected) ceEnqueue(el, 'upgrade');
      else continue;
      due.push(el);
    }
    for (const el of due) ceRun(el);
  }
  global.__oxide_ceFlush = ceFlush;
  // Reactions run when the DOM call that caused them returns.
  for (const k of ['insertBefore', 'remove', 'setInnerHTML', 'setTextContent']) {
    const f = O[k];
    O[k] = function (...a) { const r = f.apply(O, a); ceFlush(); return r; };
  }
  // attributeChangedCallback for observed attributes of upgraded elements.
  {
    const setAttr = O.setAttr;
    const removeAttr = O.removeAttr;
    const observed = (id, name) => {
      const el = cache.get(id);
      if (!el || ceState.get(el) !== 'upgraded') return null;
      const def = ceRegistry.get(el.localName);
      return def && def.observed.includes(name) ? el : null;
    };
    O.setAttr = function (id, name, value) {
      const n = String(name).toLowerCase();
      const el = observed(id, n);
      const old = el ? O.getAttr(id, n) : null;
      const r = setAttr.call(O, id, name, value);
      if (el) { ceEnqueue(el, 'attributeChangedCallback', n, old, String(value)); ceRun(el); }
      return r;
    };
    O.removeAttr = function (id, name) {
      const n = String(name).toLowerCase();
      const el = observed(id, n);
      const old = el ? O.getAttr(id, n) : null;
      const r = removeAttr.call(O, id, name);
      if (el && old !== null) { ceEnqueue(el, 'attributeChangedCallback', n, old, null); ceRun(el); }
      return r;
    };
  }

  class CustomElementRegistry {
    define(name, ctor, options) {
      name = String(name);
      if (!validCEName(name)) throw new DOMException(`"${name}" is not a valid custom element name`, 'SyntaxError');
      if (ceRegistry.has(name)) throw new DOMException(`the name "${name}" has already been used with this registry`, 'NotSupportedError');
      if (typeof ctor !== 'function') throw new TypeError('The custom element constructor must be a function');
      if (ceByCtor.has(ctor)) throw new DOMException('this constructor has already been used with this registry', 'NotSupportedError');
      // Customized built-ins (`extends: 'button'`) aren't supported (as in Safari).
      if (options && options.extends) return;
      const def = { name, ctor, observed: Array.from(ctor.observedAttributes || [], (a) => String(a).toLowerCase()) };
      ceRegistry.set(name, def);
      ceByCtor.set(ctor, def);
      O.define(name);
      for (const id of O.elementsNamed(name)) ceUpgrade(wrap(id));
      for (const resolve of ceWaiting.get(name) || []) resolve(ctor);
      ceWaiting.delete(name);
    }
    get(name) { const d = ceRegistry.get(String(name)); return d ? d.ctor : undefined; }
    getName(ctor) { const d = ceByCtor.get(ctor); return d ? d.name : null; }
    whenDefined(name) {
      name = String(name);
      if (!validCEName(name)) return Promise.reject(new DOMException(`"${name}" is not a valid custom element name`, 'SyntaxError'));
      const d = ceRegistry.get(name);
      if (d) return Promise.resolve(d.ctor);
      return new Promise((resolve) => { const l = ceWaiting.get(name) || []; l.push(resolve); ceWaiting.set(name, l); });
    }
    upgrade(root) { ceUpgradeTree(root); }
  }
  const customElements = new CustomElementRegistry();
  {
    const create = Document.prototype.createElement;
    Document.prototype.createElement = function (t) {
      const el = create.call(this, t);
      if (this === document && ceRegistry.has(el.localName)) ceUpgrade(el);
      return el;
    };
  }

  // ---------------------------------------------------------------- messaging
  class MessageEvent extends Event {
    constructor(t, i = {}) { super(t, i); this.data = i.data ?? null; this.origin = i.origin ?? ''; this.lastEventId = i.lastEventId ?? ''; this.source = i.source ?? null; this.ports = i.ports || []; }
  }
  // Structured clone and MessagePorts come from messaging.js, shared with workers, so a
  // port can move between this engine and a worker's (reCAPTCHA hands one over).
  const messaging = global.__oxide_messaging({
    EventTarget, MessageEvent, dispatch, reportError, DOMException, files,
    setTimeout: (fn, ms) => setTimeout(fn, ms),
    portSend: (port, json, ports) => O.portSend(port, json, ports),
    newPortId: () => O.newPortId(),
    ports: windowRealm(O.parentWindow()).ports,
  });
  delete global.__oxide_messaging;
  const { MessagePort, MessageChannel } = messaging;
  realm.ports = messaging.portTable;
  realm.serialize = messaging.serialize;
  realm.origin = () => O.origin();
  realm.fire = (target, type) => dispatch(target, trusted(new Event(type)));
  // Same-window and frame messages: cloned, and on failure sent as they are (frames
  // only carry JSON anyway).
  function cloneMessage(v) { try { return messaging.structuredClone(v); } catch (_) { return v; } }
  global.__oxide_portMessage = (port, json, ports) => messaging.deliverPortMessage(port, json, ports);

  // Dedicated workers: a second engine on its own thread (worker.rs). Same-origin and
  // blob: scripts only; messages are structured clones that may transfer MessagePorts.
  const workers = new Map(); // id -> Worker
  let nextWorker = 1;
  class Worker extends EventTarget {
    constructor(url, options) {
      super();
      if (arguments.length === 0) throw new TypeError("Failed to construct 'Worker': 1 argument required, but only 0 present.");
      const href = new URL(String(url), document.baseURI).href;
      const opts = options && typeof options === 'object' ? options : {};
      if (opts.type === 'module') throw new TypeError("Failed to construct 'Worker': module workers are not supported yet.");
      let source = null;
      if (href.startsWith('blob:')) {
        const blob = blobStore.get(href);
        if (!blob) throw new DOMException(`Failed to construct 'Worker': the script at '${href}' cannot be accessed.`, 'SecurityError');
        source = new TextDecoder().decode(blob._bytes);
      } else if (!O.sameOrigin(href)) {
        throw new DOMException(`Failed to construct 'Worker': Script at '${href}' cannot be accessed from origin '${O.origin()}'.`, 'SecurityError');
      }
      Object.defineProperty(this, '_id', { value: nextWorker++ });
      Object.defineProperty(this, '_handlers', { value: {} });
      const nav = {};
      for (const k of ['userAgent', 'appVersion', 'platform', 'language', 'languages', 'hardwareConcurrency', 'onLine', 'deviceMemory']) {
        if (navigator[k] !== undefined) nav[k] = navigator[k];
      }
      workers.set(this._id, this);
      if (!O.workerStart(this._id, href, source, String(opts.name ?? ''), JSON.stringify(nav))) {
        // Too many workers or no worker support: fail like a script that didn't load.
        setTimeout(() => this._error(new Event('error')), 0);
      }
    }
    postMessage(message, transfer) {
      const { json, ports } = messaging.serialize(message, messaging.transferList(transfer));
      O.workerPost(this._id, json, ports);
    }
    terminate() { workers.delete(this._id); O.workerTerminate(this._id); }
    _fire(ev) {
      dispatch(this, ev);
      const h = this._handlers[ev.type];
      if (typeof h === 'function') {
        try { if (h.call(this, ev) === false) ev.preventDefault(); } catch (e) { reportError(e); }
      }
      return !ev.defaultPrevented;
    }
    _error(ev) { this._fire(ev); }
  }
  for (const type of ['message', 'messageerror', 'error']) {
    Object.defineProperty(Worker.prototype, 'on' + type, {
      get() { return this._handlers[type] || null; },
      set(fn) { this._handlers[type] = typeof fn === 'function' ? fn : null; },
      configurable: true, enumerable: true,
    });
  }
  global.__oxide_workerMessage = (id, json, portIds) => {
    const w = workers.get(id);
    if (!w) return;
    let msg;
    try { msg = messaging.deserialize(json, portIds); } catch (e) { w._fire(new MessageEvent('messageerror', {})); return; }
    w._fire(new MessageEvent('message', { data: msg.value, ports: msg.ports }));
  };
  global.__oxide_workerError = (id, message, filename, load) => {
    const w = workers.get(id);
    if (!w) return;
    // A script that failed to load fires a plain `error` Event (HTML); a runtime error
    // an ErrorEvent, which reaches the window's onerror if the page doesn't cancel it.
    if (load) { w._fire(new Event('error')); return; }
    w._fire(new ErrorEvent('error', { message, filename, lineno: 0, colno: 0, cancelable: true }));
  };
  class BroadcastChannel extends EventTarget { constructor(name) { super(); this.name = String(name); } postMessage() {} close() {} }

  // ---------------------------------------------------------------- Image / Audio constructors
  function Image(width, height) {
    const img = document.createElement('img');
    if (width !== undefined) img.setAttribute('width', String(width));
    if (height !== undefined) img.setAttribute('height', String(height));
    return img;
  }
  Image.prototype = H.HTMLImageElement.prototype;
  function Audio(src) { const a = document.createElement('audio'); if (src !== undefined) a.setAttribute('src', String(src)); return a; }
  function Option(text = '', value, defaultSelected, selected) {
    const o = document.createElement('option');
    o.textContent = String(text);
    if (value !== undefined) o.setAttribute('value', String(value));
    if (defaultSelected || selected) o.setAttribute('selected', '');
    return o;
  }
  Audio.prototype = H.HTMLAudioElement.prototype;
  Option.prototype = H.HTMLOptionElement.prototype;

  // ---------------------------------------------------------------- misc web APIs
  // Web storage. `localStorage` lives in the browser (per origin, persisted): the native
  // copy answers reads at once and writes go back to the browser. `sessionStorage`
  // stays in this page. Both are Proxies, so `localStorage.key = 'v'` works too.
  const storageBackend = new WeakMap();
  class Storage {
    getItem(k) { return storageBackend.get(this).get(String(k)); }
    setItem(k, v) {
      if (!storageBackend.get(this).set(String(k), String(v)))
        throw new DOMException(`Setting the value of '${k}' exceeded the quota.`, 'QuotaExceededError');
    }
    removeItem(k) { storageBackend.get(this).remove(String(k)); }
    clear() { storageBackend.get(this).clear(); }
    key(i) { return storageBackend.get(this).keys()[i] ?? null; }
    get length() { return storageBackend.get(this).keys().length; }
  }
  function makeStorage(backend) {
    const target = Object.create(Storage.prototype);
    storageBackend.set(target, backend);
    const own = (p) => typeof p === 'string' && !(p in Storage.prototype) && backend.get(p) !== null;
    const proxy = new Proxy(target, {
      get(t, p) { return own(p) ? backend.get(p) : Reflect.get(t, p, proxy); },
      set(t, p, v) { if (typeof p === 'symbol' || p in Storage.prototype) return Reflect.set(t, p, v); t.setItem(p, v); return true; },
      has(t, p) { return own(p) || p in t; },
      deleteProperty(t, p) { if (own(p)) backend.remove(p); return true; },
      ownKeys() { return backend.keys(); },
      getOwnPropertyDescriptor(t, p) { return own(p) ? { value: backend.get(p), writable: true, enumerable: true, configurable: true } : undefined; },
    });
    storageBackend.set(proxy, backend);
    return proxy;
  }
  const localStorageArea = makeStorage({
    get: (k) => O.lsGet(k), set: (k, v) => O.lsSet(k, v), remove: (k) => O.lsRemove(k), clear: () => O.lsClear(), keys: () => O.lsKeys(),
  });
  const sessionMap = new Map();
  const sessionStorageArea = makeStorage({
    get: (k) => (sessionMap.has(k) ? sessionMap.get(k) : null),
    set: (k, v) => { sessionMap.set(k, v); return true; },
    remove: (k) => sessionMap.delete(k), clear: () => sessionMap.clear(), keys: () => [...sessionMap.keys()],
  });
  class StorageEvent extends Event {
    constructor(t, i = {}) { super(t, i); this.key = i.key ?? null; this.oldValue = i.oldValue ?? null; this.newValue = i.newValue ?? null; this.url = i.url ?? ''; this.storageArea = i.storageArea ?? null; }
  }
  global.__oxide_storageEvent = (key, oldValue, newValue, url) => {
    dispatch(global, trusted(new StorageEvent('storage', { key, oldValue, newValue, url, storageArea: localStorageArea })));
  };
  class Observer { constructor(cb) { this._cb = cb; } observe() {} unobserve() {} disconnect() {} takeRecords() { return []; } }
  // Intersection with the viewport, from the browser's layout. Before the first layout
  // (headless runs) everything counts as visible, so lazy loaders still do their work.
  // The interfaces are the platform's: sites ship the W3C polyfill and keep the native
  // observer only if `IntersectionObserverEntry.prototype` has `intersectionRatio`.
  const intersectionObservers = new Set();
  const ioEntries = new WeakMap(); // entry -> its fields
  class IntersectionObserverEntry {
    constructor(init) {
      const i = init || {};
      ioEntries.set(this, {
        time: Number(i.time) || 0, rootBounds: i.rootBounds || null, boundingClientRect: i.boundingClientRect || rect(),
        intersectionRect: i.intersectionRect || rect(), isIntersecting: !!i.isIntersecting,
        intersectionRatio: Number(i.intersectionRatio) || 0, target: i.target || null,
      });
    }
  }
  for (const k of ['time', 'rootBounds', 'boundingClientRect', 'intersectionRect', 'isIntersecting', 'intersectionRatio', 'target']) {
    Object.defineProperty(IntersectionObserverEntry.prototype, k, { get() { return ioEntries.get(this)[k]; }, configurable: true, enumerable: true });
  }
  // `rootMargin`: one to four lengths (px or %), CSS margin order.
  function parseRootMargin(s) {
    const parts = String(s).trim().split(/\s+/).filter(Boolean);
    if (parts.length > 4) throw new DOMException('Failed to parse rootMargin: extra tokens.', 'SyntaxError');
    const vals = parts.map((p) => {
      const m = /^(-?\d*\.?\d+(?:e[+-]?\d+)?)(px|%)?$/i.exec(p);
      if (!m || (!m[2] && Number(m[1]) !== 0)) throw new DOMException(`Failed to parse rootMargin: "${p}" is not a length or percentage.`, 'SyntaxError');
      return { v: Number(m[1]), pct: m[2] === '%' };
    });
    const [t = { v: 0, pct: false }, r = t, b = t, l = r] = vals;
    return [t, r, b, l];
  }
  class IntersectionObserver {
    constructor(cb, opts) {
      if (typeof cb !== 'function') throw new TypeError("Failed to construct 'IntersectionObserver': The callback provided as parameter 1 is not a function.");
      const o = opts || {};
      this._cb = cb; this._targets = new Map(); this.root = o.root || null;
      this._margin = parseRootMargin(o.rootMargin === undefined ? '0px' : o.rootMargin);
      this.rootMargin = this._margin.map((m) => m.v + (m.pct ? '%' : 'px')).join(' ');
      this.thresholds = Object.freeze([].concat(o.threshold === undefined ? 0 : o.threshold).map(Number).sort((a, b) => a - b));
      if (this.thresholds.some((t) => !(t >= 0 && t <= 1))) throw new RangeError('Threshold values must be numbers between 0 and 1');
      intersectionObservers.add(this);
    }
    observe(el) { if (!observeForeign(this, 'IntersectionObserver', el) && !this._targets.has(el)) { this._targets.set(el, undefined); setTimeout(() => this._check(), 0); } }
    unobserve(el) { this._targets.delete(el); for (const o of others(this)) o.unobserve(el); }
    disconnect() { this._targets.clear(); intersectionObservers.delete(this); for (const o of others(this)) o.disconnect(); }
    takeRecords() { return []; }
    _check() {
      const laidOut = O.laidOut();
      const inRoot = this.root && this.root.nodeType === 1 ? this.root : null;
      const base = inRoot ? paddingBox(inRoot) : mkRect(0, 0, innerWidth, innerHeight);
      const [mt, mr, mb, ml] = this._margin.map((m, i) => (m.pct ? (m.v * (i % 2 ? base.width : base.height)) / 100 : m.v));
      const root = mkRect(base.left - ml, base.top - mt, base.width + ml + mr, base.height + mt + mb);
      const entries = [];
      for (const [el, was] of this._targets) {
        const r = laidOut && !(inRoot && !inRoot.contains(el)) ? O.finishedRect(el.__oxideId, inRoot ? inRoot.__oxideId : -1) : null;
        let hit = !laidOut, ratio = hit ? 1 : 0, br = rect(), ir = rect();
        if (r) {
          br = mkRect(r[0], r[1], r[2], r[3]);
          // The rest is the part its scroll containers show.
          const x0 = Math.max(r[4], root.left), y0 = Math.max(r[5], root.top), x1 = Math.min(r[6], root.right), y1 = Math.min(r[7], root.bottom);
          hit = x1 >= x0 && y1 >= y0;
          if (hit) { ir = mkRect(x0, y0, x1 - x0, y1 - y0); const area = r[2] * r[3]; ratio = area > 0 ? Math.min(1, ((x1 - x0) * (y1 - y0)) / area) : 1; }
        }
        // How many thresholds it has reached; none is not intersecting, as in Chrome.
        const reached = hit ? this.thresholds.filter((t) => t <= ratio).length : 0;
        if (was !== reached) {
          this._targets.set(el, reached);
          entries.push(new IntersectionObserverEntry({ target: el, isIntersecting: reached > 0, intersectionRatio: ratio, boundingClientRect: br, intersectionRect: ir, rootBounds: root, time: O.now() }));
        }
      }
      if (entries.length) this._cb.call(this, entries, this);
    }
  }
  const recheckIntersections = () => { for (const o of intersectionObservers) o._check(); };
  // Size changes, from the browser's layout. Like browsers, an observer first reports each
  // connected target as soon as it starts observing, then every change. Layout here is
  // asynchronous, so a target that hasn't been laid out yet is first reported at 0×0
  // (what its getBoundingClientRect says too) and its real size arrives as a change
  // after the next layout; pages that skip the first callback (YouTube's grid) still see
  // the real size. Sizes are border boxes: the renderer has no computed styles to take
  // padding and borders off with. Targets that aren't rendered count as 0×0.
  const resizeObservers = new Set();
  class ResizeObserverSize { constructor(w, h) { this.inlineSize = w; this.blockSize = h; } }
  class ResizeObserverEntry {
    constructor(target, w, h) {
      this.target = target;
      this.contentRect = mkRect(0, 0, w, h);
      const sizes = Object.freeze([new ResizeObserverSize(w, h)]);
      this.borderBoxSize = sizes; this.contentBoxSize = sizes; this.devicePixelContentBoxSize = sizes;
    }
  }
  let resizeCheckQueued = false;
  function queueResizeCheck() {
    if (resizeCheckQueued) return;
    resizeCheckQueued = true;
    setTimeout(() => { resizeCheckQueued = false; recheckResizes(); }, 0);
  }
  class ResizeObserver {
    constructor(cb) {
      if (typeof cb !== 'function') throw new TypeError("Failed to construct 'ResizeObserver': parameter 1 is not of type 'Function'.");
      this._cb = cb; this._targets = new Map();
    }
    observe(el) {
      if (observeForeign(this, 'ResizeObserver', el)) return;
      if (!(el instanceof Element)) throw new TypeError("Failed to execute 'observe' on 'ResizeObserver': parameter 1 is not of type 'Element'.");
      this._targets.set(el, null);
      resizeObservers.add(this);
      queueResizeCheck();
    }
    unobserve(el) { this._targets.delete(el); for (const o of others(this)) o.unobserve(el); }
    disconnect() { this._targets.clear(); resizeObservers.delete(this); for (const o of others(this)) o.disconnect(); }
    _check() {
      const entries = [];
      for (const [el, last] of this._targets) {
        if (last === null && !el.isConnected) continue;
        const r = O.finishedRect(el.__oxideId);
        const w = r ? r[2] : 0, h = r ? r[3] : 0;
        if (last === null || w !== last[0] || h !== last[1]) { this._targets.set(el, [w, h]); entries.push(new ResizeObserverEntry(el, w, h)); }
      }
      if (entries.length) {
        try { this._cb.call(this, entries, this); } catch (e) { reportError(e); }
      }
    }
  }
  const recheckResizes = () => { for (const o of [...resizeObservers]) o._check(); };
  const b64 = 'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/';
  global.btoa = (s) => {
    s = String(s); let o = '';
    for (let i = 0; i < s.length; i += 3) {
      const [a, b, c] = [s.charCodeAt(i), s.charCodeAt(i + 1), s.charCodeAt(i + 2)];
      if (a > 255 || b > 255 || c > 255) throw new DOMException('Invalid character', 'InvalidCharacterError');
      const n = (a << 16) | ((b || 0) << 8) | (c || 0);
      o += b64[(n >> 18) & 63] + b64[(n >> 12) & 63] + (i + 1 < s.length ? b64[(n >> 6) & 63] : '=') + (i + 2 < s.length ? b64[n & 63] : '=');
    }
    return o;
  };
  global.atob = (s) => {
    s = String(s).replace(/[\s=]/g, ''); let o = ''; let buf = 0; let bits = 0;
    for (const ch of s) { const v = b64.indexOf(ch); if (v < 0) throw new DOMException('Invalid character', 'InvalidCharacterError'); buf = (buf << 6) | v; bits += 6; if (bits >= 8) { bits -= 8; o += String.fromCharCode((buf >> bits) & 255); } }
    return o;
  };

  // ---------------------------------------------------------------- WebSocket
  // The browser owns the socket; messages cross as strings and Uint8Arrays.
  const sockets = new Map();
  class CloseEvent extends Event {
    constructor(t, i = {}) { super(t, i); this.wasClean = !!i.wasClean; this.code = i.code ?? 0; this.reason = i.reason ?? ''; }
  }
  class WebSocket extends EventTarget {
    constructor(url, protocols) {
      super();
      const bad = (m) => new DOMException(`Failed to construct 'WebSocket': ${m}`, 'SyntaxError');
      let u;
      try { u = new URL(String(url), O.baseUrl()); } catch (_) { throw bad(`The URL '${url}' is invalid.`); }
      if (u.protocol === 'http:') u.protocol = 'ws:';
      else if (u.protocol === 'https:') u.protocol = 'wss:';
      if (u.protocol !== 'ws:' && u.protocol !== 'wss:') throw bad(`The URL's scheme must be either 'http', 'https', 'ws', or 'wss'.`);
      if (u.hash) throw bad('The URL contains a fragment identifier.');
      const list = protocols === undefined ? [] : typeof protocols === 'string' ? [protocols] : Array.from(protocols, String);
      if (new Set(list).size !== list.length) throw bad('The subprotocol list contains a duplicate.');
      if (list.some((p) => !/^[!#$%&'*+\-.^_`|~0-9A-Za-z]+$/.test(p))) throw bad('A subprotocol is invalid.');
      this.url = u.href; this.protocol = ''; this.extensions = ''; this.readyState = 0; this.bufferedAmount = 0; this.binaryType = 'blob';
      Object.defineProperty(this, '_id', { value: O.wsOpen(this.url, list) });
      sockets.set(this._id, this);
    }
    send(data) {
      if (this.readyState === 0) throw new DOMException("Failed to execute 'send' on 'WebSocket': Still in CONNECTING state.", 'InvalidStateError');
      if (this.readyState !== 1) return;
      if (typeof data === 'string') { O.wsSend(this._id, data); return; }
      const b = isBlob(data) ? data._bytes : toBytes(data);
      if (b) O.wsSend(this._id, b instanceof Uint8Array ? b.slice() : new Uint8Array(b));
      else O.wsSend(this._id, String(data));
    }
    close(code, reason) {
      if (code !== undefined && code !== 1000 && !(code >= 3000 && code <= 4999))
        throw new DOMException(`Failed to execute 'close' on 'WebSocket': The code must be either 1000, or between 3000 and 4999. ${code} is neither.`, 'InvalidAccessError');
      reason = reason === undefined ? '' : String(reason);
      if (new TextEncoder().encode(reason).length > 123) throw new DOMException("Failed to execute 'close' on 'WebSocket': The close reason must not be greater than 123 UTF-8 bytes.", 'SyntaxError');
      if (this.readyState >= 2) return;
      this.readyState = 2;
      O.wsClose(this._id, code === undefined ? -1 : code, reason);
    }
  }
  for (const [k, v] of [['CONNECTING', 0], ['OPEN', 1], ['CLOSING', 2], ['CLOSED', 3]]) {
    Object.defineProperty(WebSocket, k, { value: v });
    Object.defineProperty(WebSocket.prototype, k, { value: v });
  }
  for (const t of ['open', 'message', 'error', 'close']) {
    Object.defineProperty(WebSocket.prototype, 'on' + t, {
      get() { const m = handlerProps.get(this); return (m && m.get(t)) || null; },
      set(fn) { let m = handlerProps.get(this); if (!m) { m = new Map(); handlerProps.set(this, m); } m.set(t, fn); },
      configurable: true,
    });
  }
  global.__oxide_ws = (id, kind, a, b, c, d) => {
    const ws = sockets.get(id);
    if (!ws) return;
    if (kind === 'open') {
      ws.readyState = 1; ws.protocol = a; ws.extensions = b;
      dispatch(ws, trusted(new Event('open')));
    } else if (kind === 'message') {
      if (ws.readyState !== 1) return;
      const data = typeof a === 'string' ? a : ws.binaryType === 'arraybuffer' ? a.buffer : new Blob([a]);
      dispatch(ws, trusted(new MessageEvent('message', { data, origin: new URL(ws.url).origin })));
    } else if (kind === 'close') {
      sockets.delete(id);
      ws.readyState = 3;
      if (d) dispatch(ws, trusted(new Event('error')));
      dispatch(ws, trusted(new CloseEvent('close', { wasClean: !!c, code: a, reason: b })));
    }
  };

  // ---------------------------------------------------------------- performance
  // Times are relative to when the page's runtime started, which stands in for the
  // navigation start (the renderer doesn't see the network timings).
  const timeOrigin = Date.now() - O.now();
  const perfEntries = [];
  class PerformanceEntry {
    constructor(name, entryType, startTime, duration, detail) {
      this.name = name; this.entryType = entryType; this.startTime = startTime; this.duration = duration;
      if (detail !== undefined) this.detail = detail;
    }
    toJSON() { return { name: this.name, entryType: this.entryType, startTime: this.startTime, duration: this.duration }; }
  }
  class PerformanceMark extends PerformanceEntry {}
  class PerformanceMeasure extends PerformanceEntry {}
  class PerformanceNavigationTiming extends PerformanceEntry {}
  // `performance.timing` (legacy, absolute epoch milliseconds). Fields the renderer
  // can't know are the navigation start; the document lifecycle fills in the rest.
  const timing = {};
  for (const k of ['navigationStart', 'unloadEventStart', 'unloadEventEnd', 'redirectStart', 'redirectEnd', 'fetchStart',
    'domainLookupStart', 'domainLookupEnd', 'connectStart', 'connectEnd', 'secureConnectionStart', 'requestStart',
    'responseStart', 'responseEnd', 'domLoading', 'domInteractive', 'domContentLoadedEventStart',
    'domContentLoadedEventEnd', 'domComplete', 'loadEventStart', 'loadEventEnd'])
    timing[k] = /^(dom(?!Loading)|load|unload|redirect|secure)/.test(k) ? 0 : timeOrigin;
  timing.toJSON = function () { const o = {}; for (const k in this) if (typeof this[k] === 'number') o[k] = this[k]; return o; };
  const perfMark = (k) => { timing[k] = timeOrigin + Math.round(O.now()); };
  const navigationEntry = () => {
    const rel = (k) => (timing[k] ? timing[k] - timeOrigin : 0);
    const e = new PerformanceNavigationTiming(location.href, 'navigation', 0, rel('loadEventEnd'));
    Object.assign(e, {
      type: 'navigate', redirectCount: 0, initiatorType: 'navigation', nextHopProtocol: '', transferSize: 0, encodedBodySize: 0,
      decodedBodySize: 0, workerStart: 0, fetchStart: 0, requestStart: 0, responseStart: 0, responseEnd: 0,
      domInteractive: rel('domInteractive'), domContentLoadedEventStart: rel('domContentLoadedEventStart'),
      domContentLoadedEventEnd: rel('domContentLoadedEventEnd'), domComplete: rel('domComplete'),
      loadEventStart: rel('loadEventStart'), loadEventEnd: rel('loadEventEnd'), unloadEventStart: 0, unloadEventEnd: 0,
    });
    return e;
  };
  class PerformanceNavigation {
    get type() { return 0; }
    get redirectCount() { return 0; }
    toJSON() { return { type: 0, redirectCount: 0 }; }
  }
  for (const [k, value] of Object.entries({ TYPE_NAVIGATE: 0, TYPE_RELOAD: 1, TYPE_BACK_FORWARD: 2, TYPE_RESERVED: 255 }))
    for (const o of [PerformanceNavigation, PerformanceNavigation.prototype]) Object.defineProperty(o, k, { value, enumerable: true });
  const performanceNavigation = new PerformanceNavigation();
  class Performance extends EventTarget {
    get timeOrigin() { return timeOrigin; }
    get timing() { return timing; }
    get navigation() { return performanceNavigation; }
    now() { return O.now(); }
    mark(name, opts) {
      const t = opts && opts.startTime !== undefined ? Number(opts.startTime) : O.now();
      const e = new PerformanceMark(String(name), 'mark', t, 0, opts ? opts.detail ?? null : null);
      perfEntries.push(e);
      return e;
    }
    measure(name, start, end) {
      const at = (m, dflt) => {
        if (m === undefined || m === null) return dflt;
        if (typeof m === 'number') return m;
        if (typeof timing[m] === 'number' && m !== 'toJSON') return timing[m] ? timing[m] - timeOrigin : 0;
        const found = perfEntries.filter((e) => e.entryType === 'mark' && e.name === m).pop();
        if (!found) throw new DOMException(`Failed to execute 'measure' on 'Performance': The mark '${m}' does not exist.`, 'SyntaxError');
        return found.startTime;
      };
      let s, e, detail;
      if (start && typeof start === 'object') {
        s = at(start.start, 0); e = start.end !== undefined ? at(start.end) : start.duration !== undefined ? s + Number(start.duration) : O.now();
        detail = start.detail ?? null;
      } else { s = at(start, 0); e = at(end, O.now()); }
      const m = new PerformanceMeasure(String(name), 'measure', s, e - s, detail ?? null);
      perfEntries.push(m);
      return m;
    }
    clearMarks(name) { for (let i = perfEntries.length - 1; i >= 0; i--) if (perfEntries[i].entryType === 'mark' && (name === undefined || perfEntries[i].name === name)) perfEntries.splice(i, 1); }
    clearMeasures(name) { for (let i = perfEntries.length - 1; i >= 0; i--) if (perfEntries[i].entryType === 'measure' && (name === undefined || perfEntries[i].name === name)) perfEntries.splice(i, 1); }
    clearResourceTimings() {}
    setResourceTimingBufferSize() {}
    getEntries() { return [navigationEntry(), ...perfEntries]; }
    getEntriesByType(type) { return type === 'navigation' ? [navigationEntry()] : perfEntries.filter((e) => e.entryType === type); }
    getEntriesByName(name, type) { return this.getEntries().filter((e) => e.name === name && (type === undefined || e.entryType === type)); }
    toJSON() { return { timeOrigin, timing: timing.toJSON(), navigation: this.navigation.toJSON() }; }
  }
  const performance = Object.create(Performance.prototype);
  class PerformanceObserver {
    constructor(cb) { this._cb = cb; }
    observe() {} disconnect() {} takeRecords() { return []; }
    static get supportedEntryTypes() { return ['mark', 'measure', 'navigation']; }
  }

  // ---------------------------------------------------------------- CSS namespace
  // `CSS.supports` answers for what Oxide's cascade implements (pages use it to pick
  // code paths, so claiming support for something that isn't rendered misleads them).
  function supportsCondition(text) {
    let s = String(text).trim();
    let i = 0;
    const ws = () => { while (i < s.length && /\s/.test(s[i])) i++; };
    const group = () => {
      // From an opening parenthesis to its match.
      let depth = 0; const start = i;
      for (; i < s.length; i++) {
        if (s[i] === '(') depth++;
        else if (s[i] === ')' && --depth === 0) { i++; return s.slice(start + 1, i - 1); }
      }
      throw new SyntaxError('unbalanced');
    };
    const inParens = () => {
      ws();
      if (s.startsWith('not', i) && /[\s(]/.test(s[i + 3] || '')) { i += 3; ws(); return !inParens(); }
      if (s.startsWith('selector(', i)) {
        i += 8; const sel = group();
        try { document.createDocumentFragment().querySelector(sel); return true; } catch (_) { return false; }
      }
      if (s[i] !== '(') throw new SyntaxError('expected (');
      const inner = group();
      const colon = inner.indexOf(':');
      // A nested condition, or a declaration.
      if (/^\s*(\(|not\s|selector\()/.test(inner)) return supportsCondition(inner);
      if (colon < 0) return false;
      return O.cssSupports(inner.slice(0, colon).trim(), inner.slice(colon + 1).trim());
    };
    let result = inParens();
    for (;;) {
      ws();
      if (s.startsWith('and', i)) { i += 3; const r = inParens(); result = result && r; } else if (s.startsWith('or', i)) { i += 2; const r = inParens(); result = result || r; } else break;
    }
    ws();
    if (i < s.length) throw new SyntaxError('trailing');
    return result;
  }
  const CSS = {
    supports(property, value) {
      if (arguments.length >= 2) return O.cssSupports(String(property), String(value));
      try { return supportsCondition(property); } catch (_) { return false; }
    },
    // CSSOM's serialize-an-identifier.
    escape(value) {
      const s = String(value); let out = '';
      for (let i = 0; i < s.length; i++) {
        const c = s.charCodeAt(i);
        if (c === 0) out += '�';
        else if ((c >= 1 && c <= 31) || c === 127 || (i === 0 && c >= 48 && c <= 57) || (i === 1 && c >= 48 && c <= 57 && s.charCodeAt(0) === 45))
          out += '\\' + c.toString(16) + ' ';
        else if (i === 0 && c === 45 && s.length === 1) out += '\\-';
        else if (c >= 128 || c === 45 || c === 95 || (c >= 48 && c <= 57) || (c >= 65 && c <= 90) || (c >= 97 && c <= 122)) out += s[i];
        else out += '\\' + s[i];
      }
      return out;
    },
    registerProperty() {},
  };
  global.CSS = CSS;

  let languageList = Object.freeze([]);
  const userLanguages = () => {
    const l = O.wants().slice(1);
    if (l.join() !== languageList.join()) languageList = Object.freeze(l);
    return languageList;
  };
  const viewportPx = (i) => Math.floor(O.viewport()[i]);
  // ---------------------------------------------------------------- window
  const document = wrap(0);
  Object.assign(global, {
    window: global, self: global, frames: global, opener: null,
    document, NodeList, HTMLCollection, HTMLFormControlsCollection, HTMLOptionsCollection, RadioNodeList, DOMTokenList, DOMStringMap, ValidityState,
    CSSStyleDeclaration, DOMRectReadOnly, DOMRect,
    Node, Element, CharacterData, Text, Comment, Document, DocumentFragment, EventTarget, Event, CustomEvent,
    UIEvent, MouseEvent, PointerEvent, KeyboardEvent, FocusEvent, InputEvent, ErrorEvent, ProgressEvent, DOMException,
    WheelEvent, DragEvent, CompositionEvent, TouchEvent, AnimationEvent, TransitionEvent, ClipboardEvent, PopStateEvent, HashChangeEvent,
    PageTransitionEvent, BeforeUnloadEvent, PromiseRejectionEvent, SubmitEvent, FormDataEvent, ToggleEvent, MediaQueryListEvent,
    SecurityPolicyViolationEvent,
    URL, URLSearchParams, Headers, Request, Response, XMLHttpRequest, Storage, DOMParser, XMLSerializer,
    TextEncoder, TextDecoder, Blob, File, FormData, AbortController, AbortSignal, NodeFilter, TreeWalker, NodeIterator,
    MessageChannel, MessagePort, MessageEvent, BroadcastChannel, Worker, WebSocket, CloseEvent, CanvasRenderingContext2D, CanvasGradient, CanvasPattern,
    ImageData, ImageBitmap, createImageBitmap, Path2D, TextMetrics, Image, Audio, Option, MutationRecord, MediaSource, SourceBuffer, SourceBufferList, TimeRanges, MediaError,
    ReadableStream, ReadableStreamDefaultReader, ReadableStreamDefaultController, WritableStream, WritableStreamDefaultWriter, TransformStream, TextDecoderStream, TextEncoderStream,
    MutationObserver, ResizeObserver, ResizeObserverEntry, ResizeObserverSize, PerformanceObserver, Performance, PerformanceNavigation, PerformanceEntry, PerformanceMark, PerformanceMeasure, PerformanceNavigationTiming, IntersectionObserver, IntersectionObserverEntry,
    localStorage: localStorageArea, sessionStorage: sessionStorageArea, StorageEvent,
    navigator: {
      userAgent: 'Mozilla/5.0 (Windows NT 10.0; Win64; x64) Oxide/0.1', appName: 'Netscape', appVersion: '5.0', platform: 'Win32',
      vendor: '', get language() { return this.languages[0]; }, get languages() { return userLanguages(); }, onLine: true, cookieEnabled: true, hardwareConcurrency: 4,
      maxTouchPoints: 0, webdriver: false, doNotTrack: '1',
      // No plugins, and PDFs don't open in the browser.
      plugins: Object.assign(Object.create(PluginArray.prototype), { length: 0 }), mimeTypes: Object.assign(Object.create(MimeTypeArray.prototype), { length: 0 }),
      pdfViewerEnabled: false,
      sendBeacon: (url, data) => { startFetch(url, { method: 'POST', body: data, mode: 'no-cors', credentials: 'include' }).catch(() => {}); return true; },
      clipboard: { writeText: () => Promise.resolve(), readText: () => Promise.resolve('') },
    },
    // Whole CSS pixels, like the platform (`long`): servers reject fractional sizes.
    screen: { get width() { return viewportPx(0); }, get height() { return viewportPx(1); }, get availWidth() { return viewportPx(0); }, get availHeight() { return viewportPx(1); }, availLeft: 0, availTop: 0, colorDepth: 24, pixelDepth: 24, orientation: { type: "landscape-primary", angle: 0, addEventListener() {}, removeEventListener() {} } },
    isSecureContext: true,
    performance,
    crypto: {
      // Every byte of the array from the OS CSPRNG (Math.random is neither secure nor
      // wide enough: it filled each element of a Uint32Array with only 8 bits).
      getRandomValues(a) {
        const ok = a instanceof Int8Array || a instanceof Uint8Array || a instanceof Uint8ClampedArray || a instanceof Int16Array || a instanceof Uint16Array
          || a instanceof Int32Array || a instanceof Uint32Array || a instanceof BigInt64Array || a instanceof BigUint64Array;
        if (!ok) throw new DOMException("The provided ArrayBufferView is not an integer array type.", "TypeMismatchError");
        if (a.byteLength > 65536) throw new DOMException("The ArrayBufferView's byte length exceeds 65536.", "QuotaExceededError");
        new Uint8Array(a.buffer, a.byteOffset, a.byteLength).set(O.randomBytes(a.byteLength));
        return a;
      },
      randomUUID() {
        const b = O.randomBytes(16);
        b[6] = (b[6] & 15) | 64; b[8] = (b[8] & 63) | 128; // version 4, RFC 4122 variant
        const h = b.map((x) => x.toString(16).padStart(2, "0")).join("");
        return `${h.slice(0, 8)}-${h.slice(8, 12)}-${h.slice(12, 16)}-${h.slice(16, 20)}-${h.slice(20)}`;
      },
      subtle: new SubtleCrypto(),
    },
    structuredClone(...args) { return messaging.structuredClone(...args); },
    scrollTo(x, y) { document.documentElement.scrollTo(x, y); },
    scroll(x, y) { document.documentElement.scrollTo(x, y); },
    scrollBy(x, y) { document.documentElement.scrollBy(x, y); },
    focus() {}, blur() {}, print() {}, stop() {},
    // From this window or a same-origin one: delivered as a task. (Other windows are
    // `RemoteWindow`s to each other.)
    postMessage(data, options, transfer) {
      const source = O.callerWindow(), from = windowRealm(source);
      const given = typeof options === 'object' && options ? options : { targetOrigin: options, transfer };
      const own = O.origin(), sender = from.origin();
      let target = given.targetOrigin === undefined ? '/' : String(given.targetOrigin);
      if (target === '/') target = sender;
      else if (target !== '*') {
        try { target = new URL(target).origin; } catch (_) {
          throw new DOMException(`Failed to execute 'postMessage' on 'Window': Invalid target origin '${target}' in a call to 'postMessage'.`, 'SyntaxError');
        }
      }
      const moved = given.transfer && given.transfer.length ? Array.from(given.transfer) : null;
      const sent = from.serialize(data, moved);
      if (target !== '*' && target !== own) return;
      setTimeout(() => {
        const got = messaging.deserialize(sent.json, sent.ports);
        dispatch(global, trusted(new MessageEvent('message', { data: got.value, ports: got.ports, origin: sender, source })));
      }, 0);
    },
    alert(m) { O.log('warn', 'alert: ' + m); }, confirm() { return false; }, prompt() { return null; },
    matchMedia(q) {
      const m = Object.create(MediaQueryList.prototype, { media: { value: O.mediaText(String(q)), enumerable: true } });
      Object.defineProperty(m, '_was', { value: m.matches, writable: true });
      mediaQueries.add(new WeakRef(m));
      return m;
    },
    getComputedStyle(el, pseudo) {
      const from = foreign(el);
      if (from) return from.window.getComputedStyle(el, pseudo);
      const id = idOf(el);
      const which = /^::?(before|after)$/i.exec(pseudo || '');
      if (pseudo && String(pseudo).startsWith(':') && !which) return computedStyle(id, 'none');
      return computedStyle(id, which ? which[1].toLowerCase() : '');
    },
  });
  // Media queries that listen hear when the viewport changes their answer.
  const mediaQueries = new Set(); // WeakRef(MediaQueryList)
  const watchedQueries = new Set(); // lists with listeners stay alive
  class MediaQueryList extends EventTarget {
    get matches() { return O.matchMedia(this.media); }
    addEventListener(...a) { super.addEventListener(...a); watchedQueries.add(this); }
    addListener(f) { this.addEventListener('change', f); }
    removeListener(f) { this.removeEventListener('change', f); }
    get onchange() { const m = handlerProps.get(this); return (m && m.get('change')) || null; }
    set onchange(f) { watchedQueries.add(this); let m = handlerProps.get(this); if (!m) handlerProps.set(this, (m = new Map())); m.set('change', f); }
  }
  global.MediaQueryList = MediaQueryList;
  function mediaChanged() {
    for (const ref of mediaQueries) {
      const m = ref.deref();
      if (!m) { mediaQueries.delete(ref); continue; }
      const now = m.matches;
      if (now === m._was) continue;
      m._was = now;
      dispatch(m, trusted(new MediaQueryListEvent('change', { media: m.media, matches: now })));
    }
  }
  // `getComputedStyle`: live and read-only. The values come from the cascade, run for the
  // element when a property is read.
  const computedNames = O.computedNames();
  for (const n of computedNames) cssProperties.add(n);
  for (const n of ['margin', 'padding', 'border', 'background', 'font', 'flex', 'grid', 'gap', 'inset', 'overflow', 'outline', 'transition', 'animation', 'border-radius', 'text-decoration', 'list-style', 'mask-image'])
    cssProperties.add(n);
  const readOnly = () => { throw new DOMException('These styles are computed, and therefore read-only.', 'NoModificationAllowedError'); };
  // One prototype for all of them: pages ask for thousands. Two symbols say whose it is
  // (`for…in` doesn't list them).
  const ownerId = Symbol('id'), ownerPseudo = Symbol('pseudo');
  const computedMembers = Object.create(CSSStyleDeclaration.prototype);
  const computedValue = (d, k) => { cssom.flush(); animations.flush(); return O.computed(d[ownerId], d[ownerPseudo], propertyName(k)) ?? ''; };
  const namesOf = (d) => (O.computed(d[ownerId], d[ownerPseudo], 'display') === null ? [] : computedNames);
  for (const [k, value] of Object.entries({
    _write: readOnly, setProperty: readOnly, removeProperty: readOnly,
    _text() { return ''; }, _read() { return new Map(namesOf(this).map((n) => [n, computedValue(this, n)])); },
    getPropertyValue(k) { return computedValue(this, k); }, getPropertyPriority() { return ''; }, item(i) { return namesOf(this)[i] ?? ''; },
  })) Object.defineProperty(computedMembers, k, { value });
  Object.defineProperty(computedMembers, 'length', { get() { return namesOf(this).length; } });
  function ComputedStyle(id, pseudo) { this[ownerId] = id; this[ownerPseudo] = pseudo; }
  ComputedStyle.prototype = computedMembers;
  const computedStyle = (id, pseudo) => new Proxy(new ComputedStyle(id, pseudo), declarationProxy);
  Object.defineProperty(global, 'devicePixelRatio', { get: () => O.pixelRatio(), set(v) { Object.defineProperty(global, 'devicePixelRatio', { value: v, writable: true, configurable: true }); }, configurable: true });
  Object.defineProperty(global, 'innerWidth', { get: () => viewportPx(0), configurable: true });
  Object.defineProperty(global, 'innerHeight', { get: () => viewportPx(1), configurable: true });

  // ---------------------------------------------------------------- stylesheets
  const cssom = global.__oxide_cssom({
    O, wrap, dispatch, trusted, accessor, declaration, document, DOMException, EventTarget, Event, H, Document, ShadowRoot, URL,
    location: global.location, fetch: (u) => startFetch(u, {}), base64: (b) => btoa(byteString(b)), eventHandler,
    loaded: () => (readyState === 'complete' ? Promise.resolve() : new Promise((r) => global.addEventListener('load', r, { once: true }))),
  });
  const animations = global.__oxide_animations({
    O, document, DOMException, EventTarget, Event, Element, dispatch, trusted, eventHandler, idOf, methods: Element.prototype,
    setTimer: (f, ms) => addTimer(f, ms, false, [], false), clearTimer: global.clearTimeout,
  });
  delete global.__oxide_animations;
  Object.assign(global, animations.globals);
  // Rules and animations scripts change are handed over together, a little later; what
  // depends on them can't be measured before that.
  for (const name of ['rect', 'pageRect', 'metrics', 'hitTest', 'scrollers', 'scrollState', 'scrollTo', 'elScroll', 'setElScroll']) {
    const measure = O[name];
    O[name] = (...args) => { cssom.flush(); animations.flush(); return measure(...args); };
  }
  // So are the states of form controls, which selectors ask for.
  const computed = O.computed;
  O.computed = (...args) => { global.__oxide_refreshForms(); return computed(...args); };
  delete global.__oxide_cssom;
  documentFonts = cssom.fonts;
  Object.assign(global, cssom.globals);

  // ---------------------------------------------------------------- frames
  // Same-origin windows (a parent, the documents in iframes) are here, and scripts get
  // their real global objects. Documents of other origins run in other processes: all that
  // reaches them is postMessage, which the browser routes and origin-checks. The receiver
  // learns the sender's real origin from the browser.
  const denied = () => { throw new DOMException('Blocked a frame from accessing a cross-origin frame.', 'SecurityError'); };
  // What each of them is, which is nothing for scripts to see: { kind, el, which, gone }.
  // `which`: the number of a tab this page has opened.
  const remotes = new WeakMap();
  const remote = (w) => remotes.get(w) || denied();
  const isTab = ({ kind }) => kind === 'window' || kind === 'opener';
  const tell = ({ kind, el, which }, ask, url = '') => O.tellWindow(kind, el ? el.__oxideId : which, ask, url);
  class RemoteWindow {
    constructor(kind, el = null, which = 0) { remotes.set(this, { kind, el, which, gone: false }); }
    postMessage(data, targetOrigin) {
      const t = typeof targetOrigin === 'object' && targetOrigin ? targetOrigin.targetOrigin : targetOrigin;
      const json = JSON.stringify(cloneMessage(data) ?? null);
      const { kind, el, which } = remote(this);
      O.postMessage(kind, el ? el.__oxideId : which, json === undefined ? 'null' : json, t == null ? '/' : String(t));
    }
    get closed() { const { gone, el } = remote(this); return gone || (!!el && !el.isConnected); }
    get window() { return this; }
    get self() { return this; }
    get frames() { return this; }
    get length() { return 0; }
    get parent() { return remote(this).el ? global : this; } // (A tab's is itself.)
    get top() { return remote(this).el ? global.top : isTab(remote(this)) ? this : topWindow; }
    get opener() { return remote(this).kind === 'window' ? global : null; }
    get location() { return new RemoteLocation(this); }
    set location(url) { tell(remote(this), 'go', O.resolve(String(url))); }
    get document() { return denied(); }
    close() { if (remote(this).kind === 'window') tell(remote(this), 'close'); }
    focus() { if (isTab(remote(this))) tell(remote(this), 'focus'); }
    blur() {}
  }
  // Another origin's address can be changed, not read.
  class RemoteLocation {
    #of;
    constructor(of) { this.#of = of; }
    get href() { return denied(); }
    set href(url) { this.#of.location = url; }
    replace(url) { this.#of.location = url; }
    toString() { return denied(); }
  }
  for (const name of ['protocol', 'host', 'hostname', 'port', 'pathname', 'search', 'hash', 'origin', 'assign', 'reload']) {
    Object.defineProperty(RemoteLocation.prototype, name, { get: denied, set: denied, configurable: true });
  }
  // The tabs this page has opened, by number and by name; and the page that opened this one.
  const tabs = new Map(), tabsByName = new Map();
  let openerWindow = null, tabCount = 0;
  global.__oxide_setOpened = (name) => { openerWindow = new RemoteWindow('opener'); global.name = name; };
  global.__oxide_windowClosed = (which) => {
    const w = which ? tabs.get(which) : openerWindow;
    if (w) remote(w).gone = true;
    tabs.delete(which);
  };
  // Shows `url` in the window of a name, for a link, a form (`post`: its type and body) or
  // `window.open()`. Which one that is, and whether it may be, is the browser's to say.
  // `hold`: the page wants to have to do with it later.
  function openIn(url, name, hold, post = []) {
    const special = name.toLowerCase();
    const own = special === '_self' || name === '' || ((special === '_top' || special === '_parent') && global[special.slice(1)] === global) || (name === global.name && special !== '_blank');
    if (own) {
      if (post.length) O.submit(O.resolve(url), ...post); else if (url !== '') goTo(url);
      return global;
    }
    if (special === '_top' || special === '_parent') {
      if (url !== '') O.openTab(url, special, 0, ...post);
      return global[special.slice(1)];
    }
    const frame = special !== '_blank' && document.getElementsByName(name).find((e) => e.tagName === 'IFRAME');
    if (frame) {
      if (url !== '') O.openTab(url, name, 0, ...post);
      return contentWindowOf(frame);
    }
    const target = special === '_blank' ? '' : name;
    let w = target && hold ? tabsByName.get(target) : null;
    if (w && w.closed) w = null;
    if (w && url === '') { w.focus(); return w; }
    if (!w && hold && O.recentlyUsed()) {
      w = new RemoteWindow('window', null, ++tabCount);
      tabs.set(tabCount, w);
      if (target) tabsByName.set(target, w);
    }
    O.openTab(url, target, w ? remote(w).which : 0, ...post);
    return w || null;
  }
  // Properties a page may assign over.
  function replaceable(name, get) {
    const set = (value) => { Object.defineProperty(global, name, { value, writable: true, enumerable: true, configurable: true }); };
    Object.defineProperty(global, name, { get, set, enumerable: true, configurable: true });
  }
  replaceable('opener', () => openerWindow);
  let framed = false;
  const parentWindow = new RemoteWindow('parent');
  const topWindow = new RemoteWindow('top');
  global.__oxide_setFramed = (f) => { framed = !!f; };
  replaceable('parent', () => O.parentWindow() || (framed ? parentWindow : global));
  Object.defineProperty(global, 'top', { get() { const p = O.parentWindow(); return p ? p.top : framed ? topWindow : global; }, configurable: true });
  const iframes = () => O.elementsNamed('iframe', 0);
  realm.elementOf = (w) => wrap(iframes().find((id) => O.frameWindow(id) === w) ?? -1);
  Object.defineProperty(global, 'frameElement', { get() { const p = O.parentWindow(); return p ? windowRealm(p).elementOf(global) : null; }, configurable: true });
  Object.defineProperty(global, 'closed', { get: () => O.isClosed(), configurable: true });
  replaceable('length', () => iframes().length);
  // `frames[0]`: the global object has no indexed getter to ask, so there are this many.
  for (let i = 0; i < 16; i++) {
    const set = (value) => { Object.defineProperty(global, i, { value, writable: true, enumerable: true, configurable: true }); };
    Object.defineProperty(global, i, { get() { const id = iframes()[i]; return id === undefined ? undefined : contentWindowOf(wrap(id)); }, set, configurable: true });
  }
  const remoteWindows = new WeakMap(), remoteFrames = new Set();
  function remoteWindowOf(el) {
    let w = remoteWindows.get(el);
    if (!w) { w = new RemoteWindow('child', el); remoteWindows.set(el, w); }
    return w;
  }
  // Whether an iframe starts out with a document this one may use: the initial
  // `about:blank`, until what it asks for arrives.
  function startsHere(el) {
    const sandbox = el.getAttribute('sandbox');
    if (sandbox !== null && !/(^|\s)allow-same-origin(\s|$)/i.test(sandbox)) return false;
    if (el.hasAttribute('srcdoc')) return true;
    const src = (el.getAttribute('src') || '').trim();
    return !src || /^(about|javascript):/i.test(src) || O.sameOrigin(O.resolve(src));
  }
  function contentWindowOf(el) {
    const id = el.__oxideId;
    const w = O.frameWindow(id);
    if (w) return w;
    return (!remoteFrames.has(id) && startsHere(el) && O.openFrame(id)) || remoteWindowOf(el);
  }
  Object.defineProperty(H.HTMLIFrameElement.prototype, 'contentWindow', {
    get() { return this.isConnected ? contentWindowOf(this) : null; },
    configurable: true,
  });
  Object.defineProperty(H.HTMLIFrameElement.prototype, 'contentDocument', {
    get() { try { return this.isConnected ? contentWindowOf(this).document : null; } catch (_) { return null; } },
    configurable: true,
  });
  H.HTMLIFrameElement.prototype.getSVGDocument = function () { return this.contentDocument; };
  global.__oxide_frameIsRemote = (id) => { remoteFrames.add(id); };
  // A window scripts hold shows another origin's document now: it has what a
  // `RemoteWindow` has.
  global.__oxide_remoteWindow = (win, id) => {
    const from = remoteWindowOf(wrap(id));
    for (const [name, d] of Object.entries(Object.getOwnPropertyDescriptors(RemoteWindow.prototype))) {
      if (name === 'constructor') continue;
      const get = () => { const v = from[name]; return v === from ? win : v; };
      const set = d.set && ((v) => { from[name] = v; });
      Object.defineProperty(win, name, d.get ? { get, set } : { value: d.value.bind(from) });
    }
  };
  global.__oxide_message = (data, origin, kind, which) => {
    let v = null;
    try { v = JSON.parse(data); } catch (_) {}
    const src = kind === 'child' ? contentWindowOf(wrap(which)) : kind === 'window' ? tabs.get(which) || null
      : kind === 'opener' ? openerWindow : framed ? global.parent : global;
    dispatch(global, trusted(new MessageEvent('message', { data: v, origin, source: src })));
  };
  for (const [name, i] of [['scrollX', 0], ['scrollY', 1], ['pageXOffset', 0], ['pageYOffset', 1]]) {
    Object.defineProperty(global, name, { get: () => O.scrollState()[i], configurable: true });
  }
  Object.defineProperty(global, 'outerWidth', { get: () => viewportPx(0), configurable: true });
  Object.defineProperty(global, 'outerHeight', { get: () => viewportPx(1), configurable: true });
  replaceable('origin', () => O.origin());
  // The global object is a Window (an EventTarget), as polyfills that patch
  // `Window.prototype` expect.
  class Window extends EventTarget {}
  Object.defineProperty(Window.prototype, Symbol.toStringTag, { value: 'Window', configurable: true });
  // Elements by their `id`, and frames by their `name`, are variables of the window unless
  // it has something else of that name.
  const named = (k) => {
    if (typeof k !== 'string') return undefined;
    const id = O.namedElement(k);
    if (id === null) return undefined;
    const el = wrap(id);
    return el instanceof H.HTMLIFrameElement && el.getAttribute('name') === k ? contentWindowOf(el) : el;
  };
  Object.setPrototypeOf(Window.prototype, new Proxy(Object.create(EventTarget.prototype), {
    has: (t, k) => Reflect.has(t, k) || named(k) !== undefined,
    get: (t, k, receiver) => (Reflect.has(t, k) ? Reflect.get(t, k, receiver) : named(k)),
    set: (t, k, value, receiver) => Reflect.defineProperty(receiver, k, { value, writable: true, enumerable: true, configurable: true }),
  }));
  for (const type of ofWindow) {
    Object.defineProperty(H.HTMLBodyElement.prototype, 'on' + type, {
      get() { return global['on' + type] || null; }, set(f) { global['on' + type] = f; }, enumerable: true, configurable: true,
    });
  }
  Object.setPrototypeOf(global, Window.prototype);
  global.Window = Window;
  // Bare `addEventListener(…)` calls in page scripts must still target the window.
  for (const k of ['addEventListener', 'removeEventListener', 'dispatchEvent']) {
    const f = EventTarget.prototype[k];
    global[k] = function (...a) { return f.apply(global, a); };
  }
  realm.observers = { MutationObserver, IntersectionObserver, ResizeObserver };
  Object.assign(global, { HTMLElement, customElements, CustomElementRegistry, ShadowRoot });
  Object.assign(global, H, S, { CharacterData, CDATASection, ProcessingInstruction, DocumentType, Range, StaticRange, AbstractRange, Selection, Attr, NamedNodeMap, HTMLAllCollection });
  global.getSelection = () => selection;
  global.HTMLDocument = Document;

  // ---------------------------------------------------------------- host entry points
  function inputType(el) { return el.tagName === 'INPUT' ? (el.getAttribute('type') || 'text').toLowerCase() : ''; }

  // Checkboxes and radios change state before `click` is dispatched and revert if
  // it's cancelled (HTML "legacy-pre-activation behavior").
  function preActivate(el) {
    const ty = inputType(el);
    if (ty && forms.isDisabled(el)) return null;
    if (ty === 'checkbox') {
      const was = O.isChecked(el.__oxideId), between = el.indeterminate;
      el.indeterminate = false;
      O.setChecked(el.__oxideId, !was);
      return { changed: true, undo() { O.setChecked(el.__oxideId, was); el.indeterminate = between; } };
    }
    if (ty === 'radio') {
      if (O.isChecked(el.__oxideId)) return { changed: false, undo() {} };
      const prev = radioGroup(el).filter((r) => r !== el && O.isChecked(r.__oxideId));
      for (const r of prev) O.setChecked(r.__oxideId, false);
      O.setChecked(el.__oxideId, true);
      return { changed: true, undo() { O.setChecked(el.__oxideId, false); for (const r of prev) O.setChecked(r.__oxideId, true); } };
    }
    return null;
  }

  function labelControl(label) {
    const f = label.getAttribute('for');
    if (f) return document.getElementById(f);
    return label.querySelector('input, select, textarea, button');
  }

  function formEntries(form, submitter) {
    const out = [];
    for (const c of form.querySelectorAll('input, select, textarea, button')) {
      const name = c.getAttribute('name');
      if (!name || forms.isDisabled(c)) continue;
      const t = c.tagName;
      const ty = inputType(c);
      if (t === 'BUTTON' || ['submit', 'button', 'reset', 'image'].includes(ty)) {
        if (c === submitter) out.push([name, c.getAttribute('value') ?? '']);
        continue;
      }
      if (ty === 'checkbox' || ty === 'radio') {
        if (O.isChecked(c.__oxideId)) out.push([name, c.getAttribute('value') ?? 'on']);
        continue;
      }
      if (ty === 'file') {
        const files = forms.filesOf(c);
        if (!files.length) out.push([name, new File([], '', { type: 'application/octet-stream' })]);
        for (const f of files) out.push([name, f]);
        continue;
      }
      if (t === 'SELECT') {
        for (const o of selectedOptions(c)) if (!forms.isDisabled(o)) out.push([name, o.value]);
        continue;
      }
      out.push([name, c.value]);
    }
    return out;
  }

  // What a form sends, after scripts have had a look at it.
  const collecting = new WeakSet();
  function entryList(form, submitter) {
    if (collecting.has(form)) return null;
    collecting.add(form);
    const formData = new FormData();
    try {
      formData._e.push(...formEntries(form, submitter));
      dispatch(form, trusted(new FormDataEvent('formdata', { bubbles: true, formData })));
    } finally { collecting.delete(form); }
    return formData._e;
  }
  const entryText = ([k, v]) => [k, isBlob(v) ? v.name : v];
  function submitForm(form, submitter) {
    if (!form) return;
    const ev = new Event('submit', { bubbles: true, cancelable: true });
    ev.submitter = submitter || null;
    ev.isTrusted = true;
    if (!dispatch(form, ev)) return;
    doSubmit(form, submitter);
  }

  const baseTarget = () => document.querySelector('base[target]')?.getAttribute('target') || '';
  // Whether a link or form keeps a hold on the window it opens.
  const holds = (target, rel) => {
    const says = (rel || '').toLowerCase().split(/\s+/);
    return !says.includes('noopener') && !says.includes('noreferrer') && (target.toLowerCase() !== '_blank' || says.includes('opener'));
  };
  function doSubmit(form, submitter) {
    const attr = (n) => (submitter && submitter.getAttribute('form' + n)) || form.getAttribute(n);
    const method = (attr('method') || 'get').toLowerCase();
    if (method === 'dialog') {
      const d = form.closest('dialog[open]');
      if (d) closeDialog(d, submitter ? submitter.getAttribute('value') ?? undefined : undefined);
      return;
    }
    const target = attr('target') || baseTarget();
    const hold = holds(target, form.getAttribute('rel'));
    if (method === 'post') {
      const enctype = (attr('enctype') || '').toLowerCase();
      const entries = entryList(form, submitter);
      if (!entries) return;
      const action = O.resolve(attr('action') || location.href).split('#')[0];
      const send = (...post) => openIn(action, target, hold, post);
      if (enctype === 'multipart/form-data') {
        const m = multipart(entries);
        send(m.type, ...bodyWire(m));
      } else if (enctype === 'text/plain') {
        send('text/plain', entries.map((e) => entryText(e).join('=') + '\r\n').join(''), false, null);
      } else {
        const p = new URLSearchParams();
        for (const e of entries) p.append(...entryText(e));
        send('application/x-www-form-urlencoded', p.toString(), false, null);
      }
      return;
    }
    if (method !== 'get') return;
    const params = new URLSearchParams();
    for (const e of entryList(form, submitter) || []) params.append(...entryText(e));
    const base = O.resolve(attr('action') || location.href).split('#')[0].split('?')[0];
    const url = base + '?' + params.toString();
    if (target === '' || target.toLowerCase() === '_self') O.navigate(url); else openIn(url, target, hold);
  }

  function resetForm(form) {
    if (!dispatch(form, trusted(new Event('reset', { bubbles: true, cancelable: true })))) return;
    for (const c of form.querySelectorAll('input, textarea')) {
      forms.setFlag(c, forms.FLAG.TRIED, false);
      if (['checkbox', 'radio'].includes(inputType(c))) O.setChecked(c.__oxideId, null);
      else if (inputType(c) === 'file') forms.putFiles(c, []);
      else O.setValue(c.__oxideId, c.defaultValue);
    }
    for (const s of form.querySelectorAll('select')) {
      setUnchosen(s, false);
      for (const o of s.querySelectorAll('option')) O.setChecked(o.__oxideId, null);
    }
  }

  // Focus changes with their events; `change` fires on the field being left if edited.
  function doFocus(el, visible) {
    const oldId = O.focused();
    const old = oldId === null ? null : wrap(oldId);
    if (old === el) { if (el) O.setFocus(el.__oxideId, !!visible); return; }
    if (old) {
      if (O.takeChanged(old.__oxideId)) { forms.setFlag(old, forms.FLAG.TRIED, true); dispatch(old, new Event('change', { bubbles: true })); }
      O.setFocus(-1, false);
      dispatch(old, new FocusEvent('blur', { relatedTarget: el, view: global }));
      dispatch(old, new FocusEvent('focusout', { bubbles: true, relatedTarget: el, view: global }));
    }
    if (el) {
      O.setFocus(el.__oxideId, !!visible);
      dispatch(el, new FocusEvent('focus', { relatedTarget: old, view: global }));
      dispatch(el, new FocusEvent('focusin', { bubbles: true, relatedTarget: old, view: global }));
    }
  }

  // Saves what a link with `download` leads to. False if it is another origin's, which
  // decides itself.
  function saveLink(href, name) {
    const url = O.resolve(href);
    if (/^blob:/i.test(url)) {
      const b = blobStore.get(url);
      if (b) O.saveData(b._bytes, name || b.name || '', b.type);
      return true;
    }
    if (/^data:/i.test(url)) {
      const m = /^data:([^,]*?)(;base64)?,([^]*)$/i.exec(url);
      if (!m) return true;
      try {
        const raw = unescape(m[3].replace(/#.*$/, ''));
        const text = m[2] ? atob(raw) : raw;
        const bytes = new Uint8Array(text.length);
        for (let i = 0; i < text.length; i++) bytes[i] = text.charCodeAt(i);
        O.saveData(bytes, name, m[1].split(';')[0]);
      } catch (_) {}
      return true;
    }
    let own = false;
    try { own = new URL(url).origin === O.origin(); } catch (_) {}
    if (own) O.download(url, name);
    return own;
  }

  function dispatchActivation(el, ev) {
    const pre = preActivate(el);
    const proceed = dispatch(el, ev);
    if (!proceed) { if (pre) pre.undo(); return; }
    if (pre && pre.changed) {
      if (ev.isTrusted) forms.setFlag(el, forms.FLAG.TRIED, true);
      dispatch(el, new InputEvent('input', { bubbles: true }));
      dispatch(el, new Event('change', { bubbles: true }));
    }
    // A click beside a dialog that is closed by one (its backdrop is hit as itself).
    if (el.tagName === 'DIALOG' && ev.isTrusted && el.closedBy === 'any') {
      const r = el.getBoundingClientRect();
      if (ev.clientX < r.left || ev.clientX >= r.right || ev.clientY < r.top || ev.clientY >= r.bottom) askToClose(el);
    }
    // Default action of the nearest element with activation behavior.
    for (let e = el; e && e.nodeType === 1; e = e.parentElement) {
      const ty = inputType(e);
      if (forms.activate(e, ev)) return;
      if (ty === 'checkbox' || ty === 'radio') return; // done, and not for a link around it
      if (e.tagName === 'BUTTON' || ['submit', 'reset', 'image', 'button'].includes(ty)) {
        if (forms.isDisabled(e)) return;
        const bt = e.tagName === 'BUTTON' ? (e.getAttribute('type') || 'submit').toLowerCase() : ty;
        // A button that is told of another element doesn't submit unless it says so.
        const told = !e.hasAttribute('type') && (e.hasAttribute('commandfor') || e.hasAttribute('command'));
        if (e.form && !told && (bt === 'submit' || bt === 'image')) submitForm(e.form, e);
        else if (e.form && bt === 'reset') resetForm(e.form);
        else if (!e.form || !told) forms.command(e);
        return;
      }
      if (e.tagName === 'LABEL') {
        const c = labelControl(e);
        if (c && c !== el && !c.contains(el)) {
          if (O.isTextField(c.__oxideId)) doFocus(c, false); else c.click();
        }
        return;
      }
      if (e.tagName === 'SUMMARY' && e.parentElement && e.parentElement.tagName === 'DETAILS') {
        e.parentElement.toggleAttribute('open');
        e.parentElement.dispatchEvent(new Event('toggle'));
        return;
      }
      if ((e.tagName === 'A' || e.tagName === 'AREA') && e.hasAttribute('href')) {
        const href = e.getAttribute('href').trim();
        if (/^javascript:/i.test(href)) {
          try { (0, eval)(decodeURIComponent(href.slice(11))); } catch (err) { reportError(err); }
        } else if (e.hasAttribute('download') && saveLink(href, e.getAttribute('download'))) {
          // Done: a file to save, not a place to go to.
        } else {
          const target = e.getAttribute('target') || baseTarget();
          openIn(O.resolve(href), target, holds(target, e.getAttribute('rel')));
        }
        return;
      }
    }
  }
  // Where the pointer is (viewport CSS px), from the browser, and how it last moved.
  const pointerAt = { x: 0, y: 0, dx: 0, dy: 0, buttons: 0, clicks: 0, pressed: null };
  const heldKeys = { ctrlKey: false, shiftKey: false, altKey: false, metaKey: false };
  function mouseInit(el, init) {
    let ox = 0, oy = 0;
    if (el && el.getBoundingClientRect) { const r = el.getBoundingClientRect(); ox = pointerAt.x - r.left; oy = pointerAt.y - r.top; }
    const sx = global.scrollX || 0, sy = global.scrollY || 0;
    return Object.assign({ clientX: pointerAt.x, clientY: pointerAt.y, pageX: pointerAt.x + sx, pageY: pointerAt.y + sy, screenX: pointerAt.x, screenY: pointerAt.y,
      offsetX: ox, offsetY: oy, movementX: pointerAt.dx, movementY: pointerAt.dy, buttons: pointerAt.buttons, composed: true, ...heldKeys }, init);
  }
  // `setPointerCapture`: the element that gets the pointer's events until it is released.
  let captured = null, toCapture = null;
  function captureTarget(el) {
    if (captured !== toCapture) {
      const from = captured;
      captured = toCapture;
      if (from && from.isConnected) dispatch(from, trusted(new PointerEvent('lostpointercapture', mouseInit(from, { bubbles: true, view: global }))));
      if (captured) dispatch(captured, trusted(new PointerEvent('gotpointercapture', mouseInit(captured, { bubbles: true, view: global }))));
    }
    if (captured && !captured.isConnected) captured = toCapture = null;
    return captured || el;
  }
  Object.assign(Element.prototype, {
    setPointerCapture(id) {
      if (Number(id) !== 1) throw new DOMException('No active pointer with the given id is found.', 'NotFoundError');
      if (!this.isConnected) throw new DOMException('The element is not in the document.', 'InvalidStateError');
      if (pointerAt.buttons) toCapture = this;
    },
    releasePointerCapture(id) {
      if (Number(id) !== 1) throw new DOMException('No active pointer with the given id is found.', 'NotFoundError');
      if (toCapture === this) toCapture = null;
    },
    hasPointerCapture(id) { return Number(id) === 1 && toCapture === this; },
  });

  // Drag and drop within the page. A drag starts when the pointer moves with the button
  // down on something draggable; its events then take the place of the pointer's.
  class DataTransferItem {
    constructor(type, value) { this.kind = typeof value === 'string' ? 'string' : 'file'; this.type = type; Object.defineProperty(this, '_value', { value }); }
    getAsString(cb) { if (this.kind === 'string' && cb) setTimeout(() => cb(this._value), 0); }
    getAsFile() { return this.kind === 'file' ? this._value : null; }
    webkitGetAsEntry() { return null; }
  }
  class DataTransferItemList extends Array {
    static get [Symbol.species]() { return Array; }
    add(value, type) {
      const item = typeof value === 'object' && value ? new DataTransferItem(value.type || '', value) : new DataTransferItem(String(type).toLowerCase(), String(value));
      if (item.kind === 'string' && this.some((i) => i.kind === 'string' && i.type === item.type)) throw new DOMException('An item of this type is already there.', 'NotSupportedError');
      this.push(item);
      return item;
    }
    remove(i) { this.splice(i, 1); }
    clear() { this.length = 0; }
  }
  const dataFormat = (f) => { f = String(f).toLowerCase(); return f === 'text' ? 'text/plain' : f === 'url' ? 'text/uri-list' : f; };
  class DataTransfer {
    constructor() {
      this.dropEffect = 'none'; this.effectAllowed = 'none';
      Object.defineProperties(this, { items: { value: new DataTransferItemList(), enumerable: true }, _mode: { value: 'readwrite', writable: true } });
    }
    get types() { return Object.freeze([...new Set(this.items.map((i) => (i.kind === 'file' ? 'Files' : i.type)))]); }
    get files() { return forms.fileList(this._mode === 'protected' ? [] : this.items.filter((i) => i.kind === 'file').map((i) => i._value)); }
    getData(f) {
      const item = this._mode === 'protected' ? null : this.items.find((i) => i.kind === 'string' && i.type === dataFormat(f));
      return item ? item._value : '';
    }
    setData(f, v) {
      if (this._mode !== 'readwrite') return;
      this.clearData(f);
      this.items.add(String(v), dataFormat(f));
    }
    clearData(f) {
      if (this._mode !== 'readwrite') return;
      for (let i = this.items.length - 1; i >= 0; i--) if (this.items[i].kind === 'string' && (f === undefined || this.items[i].type === dataFormat(f))) this.items.remove(i);
    }
    setDragImage() {}
  }
  Object.assign(global, { DataTransfer, DataTransferItem, DataTransferItemList, FileList, FileReader });
  let drag = null; // { source, x, y, data?, over?, drops? }
  const draggableAt = (el) => {
    for (let e = el; e; e = e.parentElement) {
      const d = e.getAttribute('draggable');
      if (d === 'true' || (d !== 'false' && ((e.tagName === 'A' && e.hasAttribute('href')) || e.tagName === 'IMG'))) return e;
    }
    return null;
  };
  const dragEvent = (type, el, cancelable = true) => {
    drag.data._mode = type === 'dragstart' ? 'readwrite' : type === 'drop' ? 'readonly' : 'protected';
    const ev = trusted(new DragEvent(type, mouseInit(el, { bubbles: true, cancelable, view: global, dataTransfer: drag.data })));
    dispatch(el, ev);
    return ev.defaultPrevented;
  };
  // Returns whether the move belongs to a drag.
  function dragMove(el) {
    if (!drag) return false;
    if (!drag.data) {
      if (Math.abs(pointerAt.x - drag.x) < 4 && Math.abs(pointerAt.y - drag.y) < 4) return false;
      drag.data = new DataTransfer();
      drag.data.effectAllowed = 'uninitialized';
      if (drag.source.tagName === 'A') drag.data.setData('text/uri-list', drag.source.href);
      else if (drag.source.tagName === 'IMG') drag.data.setData('text/uri-list', drag.source.src);
      if (!drag.source.isConnected || dragEvent('dragstart', drag.source)) { drag = null; return false; }
      pointerAt.taken = 2;
      O.pressTaken();
      toCapture = null;
      dispatch(captureTarget(el), trusted(new PointerEvent('pointercancel', mouseInit(el, { bubbles: true, view: global }))));
    }
    const allowed = drag.data.effectAllowed;
    const effect = { none: 'none', link: 'link', linkMove: 'link', move: 'move' }[allowed] || 'copy';
    if (drag.source.isConnected) dragEvent('drag', drag.source);
    if (drag.over !== el) {
      const from = drag.over;
      drag.over = el;
      drag.data.dropEffect = effect;
      dragEvent('dragenter', el);
      if (from && from.isConnected) dragEvent('dragleave', from, false);
    }
    drag.data.dropEffect = effect;
    const taken = dragEvent('dragover', el), chosen = drag.data.dropEffect;
    drag.drops = taken && chosen !== 'none' && (allowed === 'uninitialized' || allowed === 'all' || allowed.toLowerCase().includes(chosen));
    return true;
  }
  function dragEnd(el) {
    const { drops, over, data } = drag;
    const effect = drops ? data.dropEffect : 'none';
    if (drops) dragEvent('drop', over && over.isConnected ? over : el);
    else if (over && over.isConnected) dragEvent('dragleave', over, false);
    data.dropEffect = effect;
    if (drag.source.isConnected) dragEvent('dragend', drag.source, false);
    drag = null;
    pointerAt.clicks = -1; // no click follows
  }

  global.__oxide_mousemove = (id, x, y) => {
    pointerAt.dx = x - pointerAt.x; pointerAt.dy = y - pointerAt.y;
    pointerAt.x = x; pointerAt.y = y;
    // A press keeps the pointer's events coming when it leaves the page.
    const under = id === null ? (pointerAt.buttons ? document.documentElement : null) : wrap(id);
    if (!under || dragMove(under)) return;
    forms.move(under);
    const el = captureTarget(under);
    dispatch(el, trusted(new PointerEvent('pointermove', mouseInit(el, { bubbles: true, cancelable: true, view: global, button: -1, pressure: pointerAt.buttons ? 0.5 : 0 }))));
    if (el.isConnected) dispatch(el, trusted(new MouseEvent('mousemove', mouseInit(el, { bubbles: true, cancelable: true, view: global }))));
  };
  global.__oxide_dispatchClick = (id) => {
    const el = wrap(id);
    if (!el) return;
    for (const type of ['pointerdown', 'mousedown', 'pointerup', 'mouseup']) {
      const e = new MouseEvent(type, mouseInit(el, { bubbles: true, cancelable: true, view: global, button: 0 }));
      e.isTrusted = true;
      dispatch(el, e);
    }
    const ev = new MouseEvent('click', mouseInit(el, { bubbles: true, cancelable: true, view: global, button: 0, detail: 1 }));
    ev.isTrusted = true;
    dispatchActivation(el, ev);
  };
  function trusted(ev) { ev.isTrusted = true; return ev; }
  global.__oxide_click = (id) => {
    const el = wrap(id);
    if (!el || pointerAt.clicks < 0) return;
    const init = mouseInit(el, { bubbles: true, cancelable: true, view: global, button: 0, detail: pointerAt.clicks || 1, buttons: 0 });
    dispatchActivation(el, trusted(new PointerEvent('click', init)));
    if (init.detail === 2 && el.isConnected) dispatch(el, trusted(new MouseEvent('dblclick', init)));
    pointerAt.clicks = 0;
  };
  // → whether the browser may scroll.
  global.__oxide_wheel = (id, deltaX, deltaY, cancelable, shiftKey, ctrlKey, altKey, metaKey) => {
    const el = id === null ? document.documentElement : wrap(id);
    const init = mouseInit(el, { bubbles: true, cancelable, view: global, deltaX, deltaY, shiftKey, ctrlKey, altKey, metaKey });
    const wheel = dispatch(el, trusted(new WheelEvent('wheel', init)));
    return dispatch(el, trusted(new WheelEvent('mousewheel', init))) && wheel;
  };
  // `down` / `up` → whether the default action may proceed.
  global.__oxide_pointer = (kind, id, button) => {
    const under = id === null ? document.documentElement : wrap(id);
    const bit = [1, 4, 2][button] || 0, down = kind === 'down';
    if (down) {
      // Presses in quick succession at one place count up (`detail`; the second is a double click).
      const last = pointerAt.pressed, now = O.now();
      const again = last && last.button === button && now - last.at < 500 && Math.abs(last.x - pointerAt.x) < 4 && Math.abs(last.y - pointerAt.y) < 4;
      pointerAt.pressed = { button, at: now, x: pointerAt.x, y: pointerAt.y, count: again ? last.count + 1 : 1 };
      pointerAt.buttons |= bit;
      drag = null;
      if (button === 0) forms.pressPopovers(under);
    } else {
      pointerAt.buttons &= ~bit;
      if (drag && drag.data && button === 0) { dragEnd(under); return true; }
      drag = null;
    }
    const detail = pointerAt.pressed ? pointerAt.pressed.count : 0;
    if (button === 0) pointerAt.clicks = detail;
    const el = captureTarget(under);
    const init = mouseInit(el, { bubbles: true, cancelable: true, view: global, button, detail, pressure: pointerAt.buttons ? 0.5 : 0 });
    const a = dispatch(el, trusted(new PointerEvent('pointer' + kind, { ...init, detail: 0 })));
    if (down) pointerAt.noMouse = !a;
    // A cancelled `pointerdown` takes the press's mouse events with it.
    const b = pointerAt.noMouse || !el.isConnected || dispatch(el, trusted(new MouseEvent('mouse' + kind, init)));
    if (down && button === 0) {
      pointerAt.taken = !b ? 2 : forms.press(under) ? 1 : 0;
      if (pointerAt.taken) O.pressTaken();
      else { const source = draggableAt(under); if (source) drag = { source, x: pointerAt.x, y: pointerAt.y }; }
    }
    if (!down) {
      if (button === 0) { forms.release(); forms.releasePopovers(under); }
      toCapture = null;
      captureTarget(el);
      if (button !== 0 && el.isConnected) dispatch(el, trusted(new PointerEvent('auxclick', init)));
      if (button === 2 && el.isConnected && dispatch(el, trusted(new PointerEvent('contextmenu', init)))) {
        const link = el.closest('a[href], area[href]');
        const image = el.closest('img');
        const at = [link ? link.href : '', image ? image.currentSrc || image.src : ''];
        O.menu(String(at[0]), String(at[1]));
      }
    }
    return a && b;
  };
  global.__oxide_hover = (oldId, newId) => {
    const from = oldId === null ? null : wrap(oldId);
    const to = newId === null ? null : wrap(newId);
    const chain = (n) => { const out = []; for (let e = n; e; ) { out.push(e); const root = e.parentElement ? null : e.getRootNode(); e = e.parentElement || (root && isShadowRoot(root) ? root.host : null); } return out; };
    const a = chain(from), b = chain(to);
    for (const [C, kind] of [[PointerEvent, 'pointer'], [MouseEvent, 'mouse']]) {
      const fire = (el, type, bubbles, relatedTarget) => dispatch(el, trusted(new C(kind + type, mouseInit(el, { bubbles, cancelable: bubbles, composed: bubbles, view: global, relatedTarget }))));
      if (from) {
        fire(from, 'out', true, to);
        for (const e of a) if (!b.includes(e)) fire(e, 'leave', false, to);
      }
      if (to) {
        fire(to, 'over', true, from);
        for (const e of b.slice().reverse()) if (!a.includes(e)) fire(e, 'enter', false, from);
      }
    }
  };
  global.__oxide_focus = (id, visible) => doFocus(id === null ? null : wrap(id), visible);
  // → whether the default action may proceed.
  global.__oxide_key = (type, id, key, code, shiftKey, ctrlKey, altKey, metaKey, repeat) => {
    const el = id === null ? document : wrap(id);
    Object.assign(heldKeys, { ctrlKey, shiftKey, altKey, metaKey });
    const ev = trusted(new KeyboardEvent(type, { bubbles: true, cancelable: true, view: global, key, code, shiftKey, ctrlKey, altKey, metaKey, repeat }));
    // Legacy fields some pages still read.
    const kc = key.length === 1 ? key.toUpperCase().charCodeAt(0) : ({ Enter: 13, Tab: 9, Escape: 27, Backspace: 8, Delete: 46, ArrowLeft: 37, ArrowUp: 38, ArrowRight: 39, ArrowDown: 40, ' ': 32 })[key] || 0;
    ev.keyCode = ev.which = kc;
    ev.charCode = type === 'keypress' && key.length === 1 ? key.charCodeAt(0) : 0;
    const proceed = dispatch(el, ev);
    if (proceed && type === 'keydown' && key === 'Escape' && forms.closeByKey()) return false;
    const dialog = proceed && type === 'keydown' && key === 'Escape' && inFront();
    if (!dialog) return proceed;
    if (dialog.closedBy !== 'none') askToClose(dialog);
    return false;
  };
  // IME composition events at the focused field.
  global.__oxide_composition = (kind, id, data) => {
    const ev = trusted(new Event(kind, { bubbles: true, cancelable: kind === 'compositionstart', composed: true }));
    ev.data = data;
    ev.locale = '';
    dispatch(id === null ? document : wrap(id), ev);
  };
  // Whether the control used the key.
  global.__oxide_controlKey = (id, key, shiftKey, ctrlKey, altKey, metaKey) => forms.key(wrap(id), key, { shiftKey, ctrlKey, altKey, metaKey });
  // The user picked option `index` of a select (from its popup, or with Up/Down):
  // it becomes the selected one, with `input` and `change` if that changed anything.
  global.__oxide_selectOption = (id, index) => {
    const sel = wrap(id);
    if (!sel || sel.tagName !== 'SELECT' || forms.isDisabled(sel)) return;
    const opts = sel.querySelectorAll('option');
    const o = opts[index];
    if (!o || o.hasAttribute('disabled') || (o.parentElement && o.parentElement.tagName === 'OPTGROUP' && o.parentElement.hasAttribute('disabled'))) return;
    if (sel.selectedIndex === index) return;
    setUnchosen(sel, false);
    forms.setFlag(sel, forms.FLAG.TRIED, true);
    opts.forEach((x, j) => O.setChecked(x.__oxideId, j === index));
    dispatch(sel, trusted(new Event('input', { bubbles: true, composed: true })));
    dispatch(sel, trusted(new Event('change', { bubbles: true })));
  };
  // Up/Down on a focused select: the previous or next enabled option.
  global.__oxide_selectStep = (id, dir) => {
    const sel = wrap(id);
    if (!sel || sel.tagName !== 'SELECT') return;
    const opts = sel.querySelectorAll('option');
    for (let i = sel.selectedIndex + dir; i >= 0 && i < opts.length; i += dir) {
      if (!opts[i].hasAttribute('disabled')) { __oxide_selectOption(id, i); return; }
    }
  };

  // `copy` / `cut` at the focused element: listeners can cancel it or replace the
  // data (`clipboardData.setData`). Returns the text to put on the clipboard, or null.
  global.__oxide_clipboard = (kind, id, text) => {
    const store = new Map([['text/plain', text]]);
    let set = false;
    const clipboardData = {
      getData: (t) => store.get(String(t).toLowerCase() === 'text' ? 'text/plain' : String(t).toLowerCase()) ?? '',
      setData: (t, v) => { store.set(String(t).toLowerCase() === 'text' ? 'text/plain' : String(t).toLowerCase(), String(v)); set = true; },
      clearData: () => { store.clear(); set = true; },
      get types() { return [...store.keys()]; },
    };
    const ev = trusted(new Event(kind, { bubbles: true, cancelable: true, composed: true }));
    ev.clipboardData = clipboardData;
    const proceed = dispatch(id === null ? document : wrap(id), ev);
    if (!proceed) return set ? (store.get('text/plain') ?? '') : null;
    return text;
  };
  global.__oxide_input = (id, inputType, data) => {
    const el = wrap(id);
    if (el) dispatch(el, trusted(new InputEvent('input', { bubbles: true, inputType, data })));
  };
  // Enter in a text field: click the form's default button, else submit.
  global.__oxide_implicitSubmit = (id) => {
    const el = wrap(id);
    const form = el && el.form;
    if (!form) return;
    const button = form.querySelectorAll('button, input').find((b) => {
      const t = b.tagName === 'BUTTON' ? (b.getAttribute('type') || 'submit').toLowerCase() : inputType(b);
      return t === 'submit' || t === 'image';
    });
    if (button) { if (!button.hasAttribute('disabled')) button.click(); return; }
    submitForm(form, null);
  };
  global.__oxide_fire = (id, type) => { const el = wrap(id); if (el) dispatch(el, new Event(type)); };
  // CSS transition and animation events (scheduled by the browser from restyles; values
  // don't animate yet). They bubble, can't be cancelled, and only reach connected elements.
  global.__oxide_motion = (id, type, name, elapsed, pseudoElement) => {
    const el = wrap(id);
    if (!el || !el.isConnected) return;
    const init = { bubbles: true, cancelable: false, elapsedTime: elapsed, pseudoElement };
    const ev = type.startsWith('transition') ? new TransitionEvent(type, { ...init, propertyName: name }) : new AnimationEvent(type, { ...init, animationName: name });
    dispatch(el, trusted(ev));
  };
  global.__oxide_fireTimer = (id) => {
    const t = timers.get(id);
    if (!t) return;
    if (!t.repeat) timers.delete(id);
    try {
      const f = typeof t.fn === 'function' ? t.fn : new Function(String(t.fn));
      f.apply(global, t.raf ? [O.now()] : t.args || []);
    } catch (e) { reportError(e); }
  };
  global.__oxide_setCurrentScript = (id) => { currentScript = id === null ? null : wrap(id); };
  global.__oxide_lifecycle = (stage) => {
    readyState = stage;
    dispatch(document, new Event('readystatechange'));
    if (stage === 'interactive') {
      perfMark('domInteractive'); perfMark('domContentLoadedEventStart');
      dispatch(document, new Event('DOMContentLoaded', { bubbles: true }));
      perfMark('domContentLoadedEventEnd');
    }
    if (stage === 'complete') {
      perfMark('domComplete'); perfMark('loadEventStart');
      dispatch(global, new Event('load')); dispatch(global, new Event('pageshow'));
      perfMark('loadEventEnd');
      scrollToFragment(false);
      setTimeout(() => { followFragment = false; }, 3000);
    }
  };
  global.__oxide_unhandledRejection = (promise, reason) => {
    const ev = trusted(new PromiseRejectionEvent('unhandledrejection', { promise, reason, cancelable: true }));
    dispatch(global, ev);
    if (!ev.defaultPrevented) O.log('error', 'Uncaught (in promise) ' + fmt(reason) + (reason && reason.stack ? '\n' + reason.stack : ''));
  };
  // The viewport changed. What `resize` handlers measure must be the page at the new
  // size, so they run once the browser has laid it out (or soon, if it has no need to).
  let resizeDue = 0;
  const fireResize = () => {
    if (!resizeDue) return;
    clearTimeout(resizeDue); resizeDue = 0;
    dispatch(global, new Event('resize')); mediaChanged(); updateChoices();
  };
  global.__oxide_media = () => { mediaChanged(); updateChoices(); };
  global.__oxide_resize = () => { clearTimeout(resizeDue); resizeDue = setTimeout(fireResize, 200); };
  // Images the parser created load like any other.
  updateImagesIn(0);
  // So do media elements, once the page's scripts have run.
  setTimeout(() => global.__oxide_mediaParsed(), 0);
  let followFragment = true;
  global.__oxide_geometry = () => {
    if (followFragment && readyState !== 'loading') scrollToFragment(false);
    fireResize(); recheckIntersections(); recheckResizes();
  };
  global.__oxide_scrolled = () => { fireScroll(document); recheckIntersections(); };
  global.__oxide_elementScrolled = (id) => { fireScroll(wrap(id)); recheckIntersections(); };
  global.__oxide_fetchDone = (id, ok, status, statusText, url, body, headers) => {
    const p = pending.get(id);
    if (!p) return;
    pending.delete(id);
    if (!ok) { p.reject(new TypeError('Failed to fetch: ' + status)); return; }
    const h = [];
    for (let i = 0; i + 1 < headers.length; i += 2) h.push([headers[i], headers[i + 1]]);
    p.resolve(new Response(body, { status, statusText, url, headers: h }));
  };
  // ---------------------------------------------------------------- dialogs
  // The open modal dialogs, the last one in front. The style system puts them over the
  // rest of the page, with their backdrops, so nothing behind can be clicked.
  let modals = [];
  const returnValues = new WeakMap();
  const focusedBefore = new WeakMap();
  const setModals = (list) => { modals = list; O.setModals(modals.map((d) => d.__oxideId)); };
  const inFront = () => modals.findLast((d) => d.isConnected && d.hasAttribute('open'));
  const toggled = (d, type, oldState, newState, cancelable) => dispatch(d, trusted(new ToggleEvent(type, { oldState, newState, cancelable })));
  function openDialog(d, modal) {
    if (d.hasAttribute('open')) {
      if (modals.includes(d) === modal) return;
      throw new DOMException('The dialog is already open.', 'InvalidStateError');
    }
    if (modal && !d.isConnected) throw new DOMException('The dialog is not in a document.', 'InvalidStateError');
    if (!toggled(d, 'beforetoggle', 'closed', 'open', true) || d.hasAttribute('open') || (modal && !d.isConnected)) return;
    d.setAttribute('open', '');
    if (modal) setModals([...modals.filter((m) => m !== d && m.isConnected), d]);
    focusedBefore.set(d, document.activeElement);
    // The first thing in it that can have the focus gets it, or the one asking for it.
    const can = (e) => O.isFocusable(e.__oxideId) && e.getAttribute('tabindex') !== '-1';
    const target = d.hasAttribute('autofocus') ? d : d.querySelector('[autofocus]') || [...d.querySelectorAll('*')].find(can) || d;
    if (target === d || can(target)) doFocus(target, false);
    setTimeout(() => toggled(d, 'toggle', 'closed', 'open', false), 0);
  }
  function closeDialog(d, value) {
    if (!d.hasAttribute('open')) return;
    toggled(d, 'beforetoggle', 'open', 'closed', false);
    if (!d.hasAttribute('open')) return;
    const wasModal = modals.includes(d);
    d.removeAttribute('open');
    if (wasModal) setModals(modals.filter((m) => m !== d));
    if (value !== undefined) returnValues.set(d, String(value));
    const back = focusedBefore.get(d);
    focusedBefore.delete(d);
    if (wasModal || d.contains(document.activeElement)) doFocus(back && back.isConnected && back !== document.body ? back : null, false);
    setTimeout(() => {
      toggled(d, 'toggle', 'open', 'closed', false);
      dispatch(d, trusted(new Event('close')));
    }, 0);
  }
  // The user, or a script on their behalf, wants it closed: the page can refuse.
  function askToClose(d, value) {
    if (d.hasAttribute('open') && dispatch(d, trusted(new Event('cancel', { cancelable: true })))) closeDialog(d, value);
  }
  Object.assign(H.HTMLDialogElement.prototype, {
    show() { openDialog(this, false); },
    showModal() { openDialog(this, true); },
    close(value) { closeDialog(this, value); },
    requestClose(value) { askToClose(this, value); },
  });
  Object.defineProperties(H.HTMLDialogElement.prototype, {
    returnValue: accessor(function () { return returnValues.get(this) ?? ''; }, function (v) { returnValues.set(this, String(v)); }),
    closedBy: accessor(function () {
      const v = (this.getAttribute('closedby') || '').toLowerCase();
      return ['any', 'closerequest', 'none'].includes(v) ? v : modals.includes(this) ? 'closerequest' : 'none';
    }, function (v) { this.setAttribute('closedby', v); }),
  });

  const forms = global.__oxide_forms({
    O, H, HTMLElement, global, document, wrap, dispatch, trusted, inputType, validityOf, willValidate, listOf, doFocus, files, FileList,
    DOMException, Event, ToggleEvent, DragEvent, DataTransfer, mouseInit, pointerAt, accessor,
    dialogs: {
      open: (d) => openDialog(d, true), close: closeDialog, ask: askToClose,
      // Popovers are in front of the page as modal dialogs are, but block nothing.
      raise: (el) => setModals([...modals.filter((m) => m !== el && m.isConnected), el]),
      lower: (el) => setModals(modals.filter((m) => m !== el)),
      isInFront: (el) => modals.indexOf(el) > modals.indexOf(inFront()),
    },
  });
  delete global.__oxide_forms;

  // ---------------------------------------------------------------- fullscreen
  // One fullscreen element per page (no nesting). The browser shows it over the whole
  // window, only right after a user gesture; a refusal or the user leaving (Esc, F11)
  // comes back as `__oxide_fullscreenExited`.
  let fullscreenEl = null;
  function setFullscreen(el, request) {
    const old = fullscreenEl;
    if (old === el) return;
    fullscreenEl = el;
    O.setFullscreen(el ? el.__oxideId : -1, request);
    const target = el && el.isConnected ? el : old && old.isConnected ? old : document;
    for (const type of ['fullscreenchange', 'webkitfullscreenchange']) dispatch(target, trusted(new Event(type, { bubbles: true, composed: true })));
  }
  function requestFullscreen() {
    if (!this.isConnected) return Promise.reject(new TypeError('The element is not connected.'));
    setFullscreen(this, true);
    return Promise.resolve();
  }
  function exitFullscreen() {
    if (!fullscreenEl) return Promise.reject(new TypeError('Not in fullscreen mode.'));
    setFullscreen(null, true);
    return Promise.resolve();
  }
  Object.assign(Element.prototype, { requestFullscreen, webkitRequestFullscreen: requestFullscreen, webkitRequestFullScreen: requestFullscreen });
  Object.assign(Document.prototype, { exitFullscreen, webkitExitFullscreen: exitFullscreen, webkitCancelFullScreen: exitFullscreen });
  Object.defineProperties(Document.prototype, {
    fullscreenElement: accessor(function () { return this === document ? fullscreenEl : null; }),
    webkitFullscreenElement: accessor(function () { return this === document ? fullscreenEl : null; }),
    webkitCurrentFullScreenElement: accessor(function () { return this === document ? fullscreenEl : null; }),
    fullscreen: accessor(function () { return this === document && !!fullscreenEl; }),
    webkitIsFullScreen: accessor(function () { return this === document && !!fullscreenEl; }),
    fullscreenEnabled: accessor(() => true),
    webkitFullscreenEnabled: accessor(() => true),
  });
  // Pages choose the event to listen to by which handler the document has.
  for (const C of [Element, Document])
    for (const type of ['fullscreenchange', 'fullscreenerror', 'webkitfullscreenchange', 'webkitfullscreenerror']) eventHandler(C.prototype, type);
  global.__oxide_fullscreenExited = () => setFullscreen(null, false);

  // --- WebAssembly from a response (the engine has the rest) ---
  // The spec streams the body into the compiler; bodies arrive whole here.
  async function wasmBytes(source) {
    const res = await source;
    if (!(res instanceof Response)) throw new TypeError('The source is not a Response.');
    if (!res.ok) throw new TypeError('HTTP status code is not ok');
    const type = (res.headers.get('content-type') || '').trim().toLowerCase();
    if (type !== 'application/wasm') throw new TypeError("Incorrect response MIME type. Expected 'application/wasm'.");
    return res.arrayBuffer();
  }
  const { compile, instantiate } = WebAssembly;
  for (const [name, value] of Object.entries({
    compileStreaming(source, options) { return wasmBytes(source).then((b) => compile(b, options)); },
    instantiateStreaming(source, imports, options) { return wasmBytes(source).then((b) => instantiate(b, imports, options)); },
  })) Object.defineProperty(WebAssembly, name, { value, writable: true, enumerable: true, configurable: true });
})(globalThis);
