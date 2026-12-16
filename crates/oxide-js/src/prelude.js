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
  let readyState = 'loading';
  let currentScript = null;

  function wrap(id) {
    if (id === null || id === undefined || id < 0) return null;
    let w = cache.get(id);
    if (w) return w;
    const t = O.nodeType(id);
    const proto = t === 1 ? (fragments.has(id) ? DocumentFragment.prototype : Element.prototype)
      : t === 3 ? Text.prototype : t === 8 ? Comment.prototype : t === 9 ? Document.prototype : Node.prototype;
    w = Object.create(proto);
    Object.defineProperty(w, '__id', { value: id });
    cache.set(id, w);
    return w;
  }
  const wrapAll = (ids) => (ids || []).map(wrap);
  function idOf(n) {
    if (n === null || n === undefined || typeof n.__id !== 'number') throw new TypeError('Argument is not a Node');
    return n.__id;
  }

  class DOMException extends Error {
    constructor(message = '', name = 'Error') { super(message); this.name = name; }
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
      this._path = [];
    }
    preventDefault() { if (this.cancelable) this.defaultPrevented = true; }
    stopPropagation() { this._stop = true; }
    stopImmediatePropagation() { this._stop = true; this._stopNow = true; }
    get returnValue() { return !this.defaultPrevented; }
    set returnValue(v) { if (!v) this.preventDefault(); }
    get srcElement() { return this.target; }
    composedPath() { return this._path.slice(); }
    initEvent(type, bubbles, cancelable) { this.type = type; this.bubbles = !!bubbles; this.cancelable = !!cancelable; }
  }
  Event.NONE = 0; Event.CAPTURING_PHASE = 1; Event.AT_TARGET = 2; Event.BUBBLING_PHASE = 3;
  class CustomEvent extends Event { constructor(t, i = {}) { super(t, i); this.detail = i.detail === undefined ? null : i.detail; } }
  class UIEvent extends Event { constructor(t, i = {}) { super(t, i); this.view = i.view || null; this.detail = i.detail || 0; } }
  class MouseEvent extends UIEvent {
    constructor(t, i = {}) {
      super(t, i);
      for (const k of ['clientX', 'clientY', 'screenX', 'screenY', 'pageX', 'pageY', 'offsetX', 'offsetY', 'button', 'buttons'])
        this[k] = i[k] || 0;
      for (const k of ['ctrlKey', 'shiftKey', 'altKey', 'metaKey']) this[k] = !!i[k];
      this.relatedTarget = i.relatedTarget || null;
    }
    getModifierState() { return false; }
  }
  class PointerEvent extends MouseEvent { constructor(t, i = {}) { super(t, i); this.pointerId = i.pointerId || 1; this.pointerType = i.pointerType || 'mouse'; } }
  class KeyboardEvent extends UIEvent {
    constructor(t, i = {}) {
      super(t, i);
      this.key = i.key || ''; this.code = i.code || ''; this.repeat = !!i.repeat;
      for (const k of ['ctrlKey', 'shiftKey', 'altKey', 'metaKey']) this[k] = !!i[k];
    }
    getModifierState() { return false; }
  }
  class FocusEvent extends UIEvent { constructor(t, i = {}) { super(t, i); this.relatedTarget = i.relatedTarget || null; } }
  class InputEvent extends UIEvent { constructor(t, i = {}) { super(t, i); this.data = i.data ?? null; this.inputType = i.inputType || ''; } }
  class ErrorEvent extends Event { constructor(t, i = {}) { super(t, i); this.message = i.message || ''; this.error = i.error ?? null; } }
  class ProgressEvent extends Event { constructor(t, i = {}) { super(t, i); this.loaded = i.loaded || 0; this.total = i.total || 0; this.lengthComputable = !!i.lengthComputable; } }

  function listenerMap(target, create) {
    let m = listeners.get(target);
    if (!m && create) { m = new Map(); listeners.set(target, m); }
    return m;
  }

  class EventTarget {
    addEventListener(type, fn, opts) {
      if (!fn) return;
      const capture = typeof opts === 'boolean' ? opts : !!(opts && opts.capture);
      const once = !!(opts && typeof opts === 'object' && opts.once);
      const m = listenerMap(this, true);
      const list = m.get(type) || [];
      if (!list.some((l) => l.fn === fn && l.capture === capture)) list.push({ fn, capture, once });
      m.set(type, list);
    }
    removeEventListener(type, fn, opts) {
      const capture = typeof opts === 'boolean' ? opts : !!(opts && opts.capture);
      const m = listenerMap(this, false);
      if (!m || !m.has(type)) return;
      m.set(type, m.get(type).filter((l) => !(l.fn === fn && l.capture === capture)));
    }
    dispatchEvent(ev) { return dispatch(this, ev); }
  }

  function parentTarget(t) {
    if (t === global) return null;
    if (t === document) return global;
    if (typeof t.__id === 'number') {
      const p = O.parent(t.__id);
      return p === null ? null : wrap(p);
    }
    return null;
  }

  function inlineHandler(target, type) {
    const props = handlerProps.get(target);
    if (props && typeof props.get(type) === 'function') return props.get(type);
    if (target === global && typeof global['on' + type] === 'function') return global['on' + type];
    if (typeof target.__id === 'number' && O.nodeType(target.__id) === 1) {
      const src = O.getAttr(target.__id, 'on' + type);
      if (src !== null) {
        let f = compiled.get(src);
        if (!f) {
          try { f = new Function('event', src); } catch (e) { reportError(e); return null; }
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
      try {
        if (typeof l.fn === 'function') l.fn.call(target, ev);
        else if (l.fn && typeof l.fn.handleEvent === 'function') l.fn.handleEvent(ev);
      } catch (e) { reportError(e); }
      if (ev._stopNow) return;
    }
    if (phase !== 1) {
      const h = inlineHandler(target, ev.type);
      if (h) {
        try { if (h.call(target, ev) === false) ev.preventDefault(); } catch (e) { reportError(e); }
      }
    }
  }

  function dispatch(target, ev) {
    ev.target = target;
    const path = [];
    for (let t = target; t; t = parentTarget(t)) path.push(t);
    ev._path = path;
    for (let i = path.length - 1; i > 0 && !ev._stop; i--) invoke(path[i], ev, 1);
    if (!ev._stop) invoke(target, ev, 2);
    if (ev.bubbles) for (let i = 1; i < path.length && !ev._stop; i++) invoke(path[i], ev, 3);
    ev.currentTarget = null;
    ev.eventPhase = 0;
    return !ev.defaultPrevented;
  }

  // ---------------------------------------------------------------- nodes
  function insert(parent, child, ref) {
    if (typeof child === 'string') child = document.createTextNode(child);
    if (fragments.has(child.__id)) {
      for (const c of child.childNodes) insert(parent, c, ref);
      return child;
    }
    if (!O.insertBefore(idOf(parent), idOf(child), ref ? idOf(ref) : -1))
      throw new DOMException('The operation would yield an incorrect node tree.', 'HierarchyRequestError');
    return child;
  }

  class Node extends EventTarget {
    get nodeType() { return O.nodeType(this.__id); }
    get nodeName() { return O.nodeName(this.__id); }
    get parentNode() { return wrap(O.parent(this.__id)); }
    get parentElement() { const p = this.parentNode; return p && p.nodeType === 1 ? p : null; }
    get childNodes() { return wrapAll(O.childNodes(this.__id)); }
    get firstChild() { return wrap(O.firstChild(this.__id)); }
    get lastChild() { return wrap(O.lastChild(this.__id)); }
    get nextSibling() { return wrap(O.next(this.__id)); }
    get previousSibling() { return wrap(O.prev(this.__id)); }
    get textContent() { return O.text(this.__id); }
    set textContent(v) { O.setText(this.__id, v === null || v === undefined ? '' : String(v)); }
    get nodeValue() { const t = this.nodeType; return t === 3 || t === 8 ? O.text(this.__id) : null; }
    set nodeValue(v) { const t = this.nodeType; if (t === 3 || t === 8) O.setText(this.__id, String(v)); }
    get isConnected() { return O.isConnected(this.__id); }
    get ownerDocument() { return this === document ? null : document; }
    appendChild(c) { return insert(this, c, null); }
    insertBefore(c, r) { return insert(this, c, r || null); }
    removeChild(c) {
      if (O.parent(idOf(c)) !== this.__id) throw new DOMException('Not a child', 'NotFoundError');
      O.remove(c.__id); return c;
    }
    replaceChild(n, o) { insert(this, n, o); O.remove(idOf(o)); return o; }
    contains(n) {
      if (!n) return false;
      for (let id = n.__id; id !== null && id !== undefined; id = O.parent(id)) if (id === this.__id) return true;
      return false;
    }
    hasChildNodes() { return O.firstChild(this.__id) !== null; }
    cloneNode(deep) { return wrap(O.cloneNode(this.__id, !!deep)); }
    getRootNode() { return this.isConnected ? document : this; }
    isSameNode(n) { return n === this; }
    isEqualNode(n) { return !!n && n.outerHTML === this.outerHTML; }
    normalize() {}
    compareDocumentPosition(other) { return this.contains(other) ? 20 : other && other.contains(this) ? 10 : 4; }
  }
  Object.assign(Node, { ELEMENT_NODE: 1, TEXT_NODE: 3, COMMENT_NODE: 8, DOCUMENT_NODE: 9, DOCUMENT_TYPE_NODE: 10, DOCUMENT_FRAGMENT_NODE: 11 });

  class CharacterData extends Node {
    get data() { return O.text(this.__id); }
    set data(v) { O.setText(this.__id, String(v)); }
    get length() { return O.text(this.__id).length; }
    remove() { O.remove(this.__id); }
  }
  class Text extends CharacterData { get wholeText() { return this.data; } }
  class Comment extends CharacterData {}

  const kebab = (p) => (p === 'cssFloat' ? 'float' : String(p).replace(/[A-Z]/g, (c) => '-' + c.toLowerCase()));
  const camel = (p) => p.replace(/-([a-z])/g, (_, c) => c.toUpperCase());

  function parseStyle(s) {
    const m = new Map();
    for (const part of (s || '').split(';')) {
      const i = part.indexOf(':');
      if (i > 0) m.set(part.slice(0, i).trim().toLowerCase(), part.slice(i + 1).trim());
    }
    return m;
  }
  function writeStyle(el, m) {
    const s = [...m].map(([k, v]) => k + ': ' + v).join('; ');
    if (s) O.setAttr(el.__id, 'style', s); else O.removeAttr(el.__id, 'style');
  }
  const styleCache = new WeakMap();
  function styleOf(el) {
    let p = styleCache.get(el);
    if (p) return p;
    const read = () => parseStyle(O.getAttr(el.__id, 'style'));
    const api = {
      setProperty(k, v) { const m = read(); if (v === '' || v === null || v === undefined) m.delete(k); else m.set(k, String(v)); writeStyle(el, m); },
      getPropertyValue(k) { return read().get(k) ?? ''; },
      removeProperty(k) { const m = read(); const old = m.get(k) ?? ''; m.delete(k); writeStyle(el, m); return old; },
      getPropertyPriority() { return ''; },
      item(i) { return [...read().keys()][i] ?? ''; },
    };
    p = new Proxy(api, {
      get(t, prop) {
        if (prop in t) return t[prop];
        if (prop === 'cssText') return O.getAttr(el.__id, 'style') ?? '';
        if (prop === 'length') return read().size;
        if (typeof prop !== 'string') return undefined;
        return read().get(kebab(prop)) ?? '';
      },
      set(t, prop, v) {
        if (prop === 'cssText') { O.setAttr(el.__id, 'style', String(v)); return true; }
        const k = kebab(String(prop)); const m = read();
        if (v === '' || v === null || v === undefined) m.delete(k); else m.set(k, String(v));
        writeStyle(el, m);
        return true;
      },
    });
    styleCache.set(el, p);
    return p;
  }

  function tokenList(el, attr) {
    const get = () => (O.getAttr(el.__id, attr) || '').split(/\s+/).filter(Boolean);
    const put = (arr) => O.setAttr(el.__id, attr, arr.join(' '));
    const list = {
      add(...t) { const a = get(); for (const x of t) if (!a.includes(x)) a.push(x); put(a); },
      remove(...t) { put(get().filter((x) => !t.includes(x))); },
      toggle(t, force) {
        const has = get().includes(t);
        const on = force === undefined ? !has : !!force;
        if (on && !has) this.add(t); else if (!on && has) this.remove(t);
        return on;
      },
      contains(t) { return get().includes(t); },
      replace(a, b) { const l = get(); const i = l.indexOf(a); if (i < 0) return false; l[i] = b; put(l); return true; },
      item(i) { return get()[i] ?? null; },
      forEach(f, thisArg) { get().forEach(f, thisArg); },
      get length() { return get().length; },
      get value() { return O.getAttr(el.__id, attr) || ''; },
      set value(v) { O.setAttr(el.__id, attr, String(v)); },
      toString() { return this.value; },
      [Symbol.iterator]() { return get()[Symbol.iterator](); },
    };
    return list;
  }

  function rect() {
    return { x: 0, y: 0, top: 0, left: 0, right: 0, bottom: 0, width: 0, height: 0, toJSON() { return this; } };
  }

  function nextElement(id, dir) {
    for (let s = dir > 0 ? O.next(id) : O.prev(id); s !== null; s = dir > 0 ? O.next(s) : O.prev(s))
      if (O.nodeType(s) === 1) return wrap(s);
    return null;
  }

  function qsa(scope, sel, first) {
    const r = O.qsa(scope, String(sel), first);
    if (r === null) throw new DOMException(`'${sel}' is not a valid selector`, 'SyntaxError');
    return r;
  }

  class Element extends Node {
    get tagName() { return O.nodeName(this.__id); }
    get localName() { return this.tagName.toLowerCase(); }
    get namespaceURI() { return 'http://www.w3.org/1999/xhtml'; }
    get id() { return O.getAttr(this.__id, 'id') ?? ''; }
    set id(v) { O.setAttr(this.__id, 'id', String(v)); }
    get className() { return O.getAttr(this.__id, 'class') ?? ''; }
    set className(v) { O.setAttr(this.__id, 'class', String(v)); }
    get classList() { return tokenList(this, 'class'); }
    get relList() { return tokenList(this, 'rel'); }
    getAttribute(n) { return O.getAttr(this.__id, String(n)); }
    getAttributeNS(_, n) { return this.getAttribute(n); }
    setAttribute(n, v) { O.setAttr(this.__id, String(n), String(v)); }
    setAttributeNS(_, n, v) { this.setAttribute(n, v); }
    removeAttribute(n) { O.removeAttr(this.__id, String(n)); }
    hasAttribute(n) { return O.getAttr(this.__id, String(n)) !== null; }
    hasAttributes() { return O.attrNames(this.__id).length > 0; }
    getAttributeNames() { return O.attrNames(this.__id); }
    toggleAttribute(n, force) {
      const has = this.hasAttribute(n);
      const on = force === undefined ? !has : !!force;
      if (on) this.setAttribute(n, ''); else this.removeAttribute(n);
      return on;
    }
    get attributes() { return O.attrNames(this.__id).map((name) => ({ name, value: O.getAttr(this.__id, name) })); }
    get children() { return wrapAll(O.children(this.__id)); }
    get childElementCount() { return O.children(this.__id).length; }
    get firstElementChild() { return wrap(O.children(this.__id)[0] ?? -1); }
    get lastElementChild() { const c = O.children(this.__id); return wrap(c[c.length - 1] ?? -1); }
    get nextElementSibling() { return nextElement(this.__id, 1); }
    get previousElementSibling() { return nextElement(this.__id, -1); }
    get innerHTML() { return O.innerHTML(this.__id); }
    set innerHTML(v) { O.setInnerHTML(this.__id, String(v)); }
    get outerHTML() { return O.outerHTML(this.__id); }
    set outerHTML(v) {
      const p = this.parentNode; if (!p) return;
      const tmp = document.createElement('div'); tmp.innerHTML = String(v);
      for (const c of tmp.childNodes) p.insertBefore(c, this);
      this.remove();
    }
    get innerText() { return this.textContent; }
    set innerText(v) { this.textContent = v; }
    get outerText() { return this.textContent; }
    querySelector(s) { return wrap(qsa(this.__id, s, true)[0] ?? -1); }
    querySelectorAll(s) { return wrapAll(qsa(this.__id, s, false)); }
    matches(s) {
      const r = O.matches(this.__id, String(s));
      if (r === null) throw new DOMException(`'${s}' is not a valid selector`, 'SyntaxError');
      return r;
    }
    webkitMatchesSelector(s) { return this.matches(s); }
    closest(s) { for (let e = this; e && e.nodeType === 1; e = e.parentElement) if (e.matches(s)) return e; return null; }
    getElementsByTagName(t) { return this.querySelectorAll(t === '*' ? '*' : String(t)); }
    getElementsByClassName(c) {
      const sel = String(c).trim().split(/\s+/).filter(Boolean).map((x) => '.' + x).join('');
      return sel ? this.querySelectorAll(sel) : [];
    }
    append(...nodes) { for (const n of nodes) insert(this, n, null); }
    prepend(...nodes) { const f = this.firstChild; for (const n of nodes) insert(this, n, f); }
    before(...nodes) { const p = this.parentNode; if (p) for (const n of nodes) insert(p, n, this); }
    after(...nodes) { const p = this.parentNode; if (!p) return; const nx = this.nextSibling; for (const n of nodes) insert(p, n, nx); }
    replaceWith(...nodes) { const p = this.parentNode; if (!p) return; for (const n of nodes) insert(p, n, this); this.remove(); }
    replaceChildren(...nodes) { O.setText(this.__id, ''); this.append(...nodes); }
    remove() { O.remove(this.__id); }
    insertAdjacentHTML(pos, html) {
      const tmp = document.createElement('div'); tmp.innerHTML = String(html);
      this.insertAdjacentElement(pos, null, tmp.childNodes);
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
    get dataset() {
      const el = this;
      return new Proxy({}, {
        get(_, p) { if (typeof p !== 'string') return undefined; const v = el.getAttribute('data-' + kebab(p)); return v === null ? undefined : v; },
        set(_, p, v) { el.setAttribute('data-' + kebab(String(p)), String(v)); return true; },
        deleteProperty(_, p) { el.removeAttribute('data-' + kebab(String(p))); return true; },
        has(_, p) { return el.hasAttribute('data-' + kebab(String(p))); },
        ownKeys() { return el.getAttributeNames().filter((n) => n.startsWith('data-')).map((n) => camel(n.slice(5))); },
        getOwnPropertyDescriptor(_, p) { const v = el.getAttribute('data-' + kebab(String(p))); return v === null ? undefined : { value: v, enumerable: true, configurable: true, writable: true }; },
      });
    }
    get hidden() { return this.hasAttribute('hidden'); }
    set hidden(v) { this.toggleAttribute('hidden', !!v); }
    get value() {
      const t = this.tagName;
      if (t === 'INPUT' || t === 'TEXTAREA') {
        const ty = (this.getAttribute('type') || '').toLowerCase();
        if (t === 'INPUT' && (ty === 'checkbox' || ty === 'radio')) return this.getAttribute('value') ?? 'on';
        return O.getValue(this.__id);
      }
      if (t === 'SELECT') { const o = this.querySelector('option[selected]') || this.querySelector('option'); return o ? o.value : ''; }
      if (t === 'OPTION') return this.getAttribute('value') ?? this.textContent.trim();
      return O.getAttr(this.__id, 'value') ?? '';
    }
    set value(v) {
      const t = this.tagName;
      if (t === 'INPUT' || t === 'TEXTAREA') { O.setValue(this.__id, String(v)); return; }
      if (t === 'SELECT') {
        for (const o of this.querySelectorAll('option')) o.toggleAttribute('selected', o.value === String(v));
        return;
      }
      O.setAttr(this.__id, 'value', String(v));
    }
    get selectedIndex() { return this.querySelectorAll('option').findIndex((o) => o.hasAttribute('selected')); }
    set selectedIndex(i) { this.querySelectorAll('option').forEach((o, j) => o.toggleAttribute('selected', j === i)); }
    get checked() { return this.hasAttribute('checked'); }
    set checked(v) { this.toggleAttribute('checked', !!v); }
    get disabled() { return this.hasAttribute('disabled'); }
    set disabled(v) { this.toggleAttribute('disabled', !!v); }
    get selected() { return this.hasAttribute('selected'); }
    set selected(v) { this.toggleAttribute('selected', !!v); }
    get href() { const h = this.getAttribute('href'); return h === null ? '' : O.resolve(h); }
    set href(v) { this.setAttribute('href', String(v)); }
    get src() { const h = this.getAttribute('src'); return h === null ? '' : O.resolve(h); }
    set src(v) { this.setAttribute('src', String(v)); }
    get action() { return O.resolve(this.getAttribute('action') || ''); }
    get form() { return this.closest('form'); }
    get elements() { return this.querySelectorAll('input, select, textarea, button'); }
    get options() { return this.querySelectorAll('option'); }
    get content() { return this; }
    click() {
      dispatchActivation(this, new MouseEvent('click', { bubbles: true, cancelable: true, button: 0, view: global }));
    }
    focus() { if (O.isFocusable(this.__id) || this.hasAttribute('tabindex')) doFocus(this, false); }
    blur() { if (O.focused() === this.__id) doFocus(null, false); }
    select() {}
    submit() { if (this.tagName === 'FORM') doSubmit(this, null); }
    requestSubmit(submitter) { if (this.tagName === 'FORM') submitForm(this, submitter || null); }
    reset() { if (this.tagName === 'FORM') resetForm(this); }
    get selectionStart() { return O.focused() === this.__id ? O.caret() : this.value.length; }
    set selectionStart(v) { if (O.focused() === this.__id) O.setCaret(v); }
    get selectionEnd() { return this.selectionStart; }
    set selectionEnd(v) { this.selectionStart = v; }
    setSelectionRange(_s, e) { if (O.focused() === this.__id) O.setCaret(e); }
    get defaultValue() { return this.tagName === 'TEXTAREA' ? this.textContent : (this.getAttribute('value') ?? ''); }
    set defaultValue(v) { if (this.tagName === 'TEXTAREA') this.textContent = String(v); else this.setAttribute('value', String(v)); }
    get defaultChecked() { return this.hasAttribute('checked'); }
    get labels() { return this.id ? document.querySelectorAll('label[for="' + this.id + '"]') : []; }
    scrollIntoView() {} scrollTo() {} scrollBy() {} scroll() {}
    getBoundingClientRect() { return rect(); }
    getClientRects() { return []; }
    get offsetWidth() { return 0; } get offsetHeight() { return 0; } get offsetTop() { return 0; } get offsetLeft() { return 0; }
    get offsetParent() { return null; }
    get clientWidth() { return 0; } get clientHeight() { return 0; } get clientTop() { return 0; } get clientLeft() { return 0; }
    get scrollWidth() { return 0; } get scrollHeight() { return 0; }
    get scrollTop() { return 0; } set scrollTop(_) {} get scrollLeft() { return 0; } set scrollLeft(_) {}
    attachShadow() { return this; }
    animate() { return { finished: Promise.resolve(), cancel() {}, play() {}, pause() {}, onfinish: null }; }
  }
  // Reflected string attributes.
  for (const a of ['title', 'lang', 'dir', 'name', 'type', 'alt', 'rel', 'target', 'placeholder', 'role', 'download', 'method', 'htmlFor', 'width', 'height', 'tabIndex', 'accessKey', 'charset', 'media', 'integrity', 'crossOrigin', 'referrerPolicy', 'loading', 'async', 'defer']) {
    const attr = a === 'htmlFor' ? 'for' : a.toLowerCase();
    if (Object.getOwnPropertyDescriptor(Element.prototype, a)) continue;
    Object.defineProperty(Element.prototype, a, {
      get() { return O.getAttr(this.__id, attr) ?? ''; },
      set(v) { O.setAttr(this.__id, attr, String(v)); },
      configurable: true,
    });
  }
  // `el.onclick = fn` style handlers.
  const handlerTypes = ['click', 'dblclick', 'mousedown', 'mouseup', 'mouseover', 'mouseout', 'mousemove', 'mouseenter', 'mouseleave',
    'keydown', 'keyup', 'keypress', 'input', 'change', 'submit', 'focus', 'blur', 'load', 'error', 'scroll', 'resize',
    'readystatechange', 'touchstart', 'touchend', 'pointerdown', 'pointerup', 'contextmenu', 'wheel'];
  for (const t of handlerTypes) {
    Object.defineProperty(EventTarget.prototype, 'on' + t, {
      get() { const m = handlerProps.get(this); return (m && m.get(t)) || null; },
      set(fn) { let m = handlerProps.get(this); if (!m) { m = new Map(); handlerProps.set(this, m); } m.set(t, typeof fn === 'function' ? fn : null); },
      configurable: true,
    });
  }

  class DocumentFragment extends Element {
    get nodeType() { return 11; }
    get nodeName() { return '#document-fragment'; }
  }

  class Document extends Node {
    get documentElement() { return wrap(O.docEl()); }
    get head() { return wrap(O.head()); }
    get body() { return wrap(O.body()); }
    get title() { return O.title(); }
    set title(v) { O.setTitle(String(v)); }
    get readyState() { return readyState; }
    get currentScript() { return currentScript; }
    get cookie() { return ''; }
    set cookie(_) {}
    get location() { return location; }
    set location(v) { location.href = v; }
    get defaultView() { return global; }
    get hidden() { return false; }
    get visibilityState() { return 'visible'; }
    get activeElement() { const f = O.focused(); return f === null ? this.body : wrap(f); }
    get referrer() { return ''; }
    get URL() { return location.href; }
    get documentURI() { return location.href; }
    get domain() { return location.hostname; }
    get baseURI() { return location.href; }
    get characterSet() { return 'UTF-8'; }
    get charset() { return 'UTF-8'; }
    get contentType() { return 'text/html'; }
    get compatMode() { return 'CSS1Compat'; }
    get scrollingElement() { return this.documentElement; }
    get forms() { return this.querySelectorAll('form'); }
    get images() { return this.querySelectorAll('img'); }
    get links() { return this.querySelectorAll('a[href], area[href]'); }
    get scripts() { return this.querySelectorAll('script'); }
    get fonts() { return { ready: Promise.resolve(), check: () => true, load: () => Promise.resolve([]), addEventListener() {} }; }
    get implementation() { return { createHTMLDocument: (t) => createDetachedDocument(t), hasFeature: () => true }; }
    createElement(t) { return wrap(O.createElement(String(t))); }
    createElementNS(_, t) { return this.createElement(String(t).replace(/^.*:/, '')); }
    createTextNode(s) { return wrap(O.createText(String(s))); }
    createComment(s) { return wrap(O.createComment(String(s))); }
    createDocumentFragment() { const id = O.createElement('oxide-fragment'); fragments.add(id); return wrap(id); }
    createEvent() { return new Event(''); }
    createRange() { return { setStart() {}, setEnd() {}, selectNodeContents() {}, collapse() {}, getBoundingClientRect: rect, createContextualFragment: (h) => { const f = this.createDocumentFragment(); f.innerHTML = h; return f; } }; }
    createTreeWalker(root) { return { currentNode: root, nextNode() { return null; } }; }
    getElementById(i) { return wrap(O.byId(String(i))); }
    querySelector(s) { return wrap(qsa(0, s, true)[0] ?? -1); }
    querySelectorAll(s) { return wrapAll(qsa(0, s, false)); }
    getElementsByTagName(t) { return this.querySelectorAll(t === '*' ? '*' : String(t)); }
    getElementsByClassName(c) { return Element.prototype.getElementsByClassName.call(this, c); }
    getElementsByName(n) { return this.querySelectorAll(`[name="${String(n).replace(/"/g, '\\"')}"]`); }
    hasFocus() { return true; }
    write(...s) { reportWarn('document.write is not supported: ' + s.join('').slice(0, 80)); }
    writeln(...s) { this.write(...s); }
    open() { return this; } close() {}
    execCommand() { return false; }
    getSelection() { return { rangeCount: 0, removeAllRanges() {}, addRange() {}, toString: () => '' }; }
    elementFromPoint() { return null; }
    exitFullscreen() { return Promise.resolve(); }
  }

  // A separate document (`createHTMLDocument`, `DOMParser`): a detached <html> subtree in
  // the same arena, so scratch work (e.g. jQuery's feature tests) never touches the page.
  class DetachedDocument extends Document {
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
    Object.defineProperty(d, '__html', { value: html });
    // The wrapper's own id is the <html>, so node operations stay inside it.
    Object.defineProperty(d, '__id', { value: html });
    if (title !== undefined) d.title = title;
    return d;
  }
  class DOMParser {
    parseFromString(str, _type) {
      const d = createDetachedDocument();
      const s = String(str);
      const head = s.match(/<head[^>]*>([\s\S]*?)<\/head>/i);
      const body = s.match(/<body[^>]*>([\s\S]*)<\/body>/i);
      if (head) O.setInnerHTML(d.head.__id, head[1]);
      O.setInnerHTML(d.body.__id, body ? body[1] : s.replace(/<head[^>]*>[\s\S]*?<\/head>/i, ''));
      return d;
    }
  }

  // ---------------------------------------------------------------- console
  function fmt(v) {
    if (typeof v === 'string') return v;
    if (v instanceof Error) return (v.name || 'Error') + ': ' + v.message;
    if (v && typeof v.__id === 'number') return '<' + String(v.nodeName).toLowerCase() + '>';
    if (typeof v === 'object' && v !== null) { try { return JSON.stringify(v); } catch (_) { return String(v); } }
    return String(v);
  }
  const out = (level) => (...args) => O.log(level, args.map(fmt).join(' '));
  function reportError(e) { O.log('error', 'Uncaught ' + fmt(e) + (e && e.stack ? '\n' + e.stack : '')); }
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
  global.setTimeout = (fn, ms, ...args) => addTimer(fn, ms, false, args, false);
  global.setInterval = (fn, ms, ...args) => addTimer(fn, ms, true, args, false);
  global.clearTimeout = global.clearInterval = (id) => { if (timers.delete(id)) O.clearTimer(id); };
  global.requestAnimationFrame = (fn) => addTimer(fn, 16, false, [], true);
  global.cancelAnimationFrame = global.clearTimeout;
  global.requestIdleCallback = (fn) => addTimer(() => fn({ didTimeout: false, timeRemaining: () => 10 }), 1, false, [], false);
  global.cancelIdleCallback = global.clearTimeout;
  global.queueMicrotask = (fn) => { Promise.resolve().then(fn); };

  // ---------------------------------------------------------------- location & history
  const parts = () => O.urlParts(O.href(), '');
  global.location = {
    get href() { return O.href(); }, set href(v) { O.navigate(String(v)); },
    get protocol() { return parts()[1]; }, get host() { return parts()[2]; }, get hostname() { return parts()[3]; },
    get port() { return parts()[4]; }, get pathname() { return parts()[5]; }, get search() { return parts()[6]; },
    get hash() { return parts()[7]; }, set hash(v) { O.setUrl('#' + String(v).replace(/^#/, '')); },
    get origin() { return parts()[8]; },
    assign(u) { O.navigate(String(u)); }, replace(u) { O.navigate(String(u)); }, reload() { O.navigate(O.href()); },
    toString() { return O.href(); },
  };
  global.history = {
    length: 1, state: null, scrollRestoration: 'auto',
    pushState(s, _t, u) { this.state = s; if (u !== undefined && u !== null) O.setUrl(String(u)); },
    replaceState(s, _t, u) { this.state = s; if (u !== undefined && u !== null) O.setUrl(String(u)); },
    back() {}, forward() {}, go() {},
  };

  // ---------------------------------------------------------------- URL
  class URLSearchParams {
    constructor(init = '') {
      this._p = [];
      if (typeof init === 'string') {
        for (const pair of init.replace(/^\?/, '').split('&')) {
          if (!pair) continue;
          const i = pair.indexOf('=');
          const dec = (s) => { try { return decodeURIComponent(s.replace(/\+/g, ' ')); } catch (_) { return s; } };
          this._p.push(i < 0 ? [dec(pair), ''] : [dec(pair.slice(0, i)), dec(pair.slice(i + 1))]);
        }
      } else if (init && typeof init === 'object') {
        for (const [k, v] of (Array.isArray(init) ? init : Object.entries(init))) this._p.push([String(k), String(v)]);
      }
    }
    get(k) { const e = this._p.find((p) => p[0] === k); return e ? e[1] : null; }
    getAll(k) { return this._p.filter((p) => p[0] === k).map((p) => p[1]); }
    has(k) { return this._p.some((p) => p[0] === k); }
    set(k, v) { this.delete(k); this._p.push([String(k), String(v)]); }
    append(k, v) { this._p.push([String(k), String(v)]); }
    delete(k) { this._p = this._p.filter((p) => p[0] !== k); }
    forEach(f) { for (const [k, v] of this._p) f(v, k, this); }
    entries() { return this._p[Symbol.iterator](); }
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
      if (p === null) throw new TypeError(`Invalid URL: ${u}`);
      [this.href, this.protocol, this.host, this.hostname, this.port, this.pathname, this.search, this.hash, this.origin] = p;
      this.searchParams = new URLSearchParams(this.search);
      this.username = ''; this.password = '';
    }
    toString() { return this.href; }
    toJSON() { return this.href; }
    static canParse(u, b) { return O.urlParts(String(u), b === undefined ? '' : String(b)) !== null; }
    static createObjectURL() { return 'blob:oxide'; }
    static revokeObjectURL() {}
  }

  // ---------------------------------------------------------------- fetch & XHR
  const pending = new Map();
  class Headers {
    constructor(init) { this._h = new Map(); if (init) for (const [k, v] of (init instanceof Headers ? init._h : Array.isArray(init) ? init : Object.entries(init))) this._h.set(String(k).toLowerCase(), String(v)); }
    get(k) { return this._h.get(String(k).toLowerCase()) ?? null; }
    has(k) { return this._h.has(String(k).toLowerCase()); }
    set(k, v) { this._h.set(String(k).toLowerCase(), String(v)); }
    append(k, v) { this.set(k, v); }
    delete(k) { this._h.delete(String(k).toLowerCase()); }
    forEach(f) { this._h.forEach((v, k) => f(v, k, this)); }
    entries() { return this._h.entries(); }
    [Symbol.iterator]() { return this._h.entries(); }
  }
  class Response {
    constructor(body = '', init = {}) {
      this._body = String(body ?? ''); this.status = init.status ?? 200; this.statusText = init.statusText ?? '';
      this.ok = this.status >= 200 && this.status < 300; this.headers = new Headers(init.headers); this.url = init.url || '';
      this.redirected = false; this.type = 'basic'; this.bodyUsed = false;
    }
    text() { this.bodyUsed = true; return Promise.resolve(this._body); }
    json() { this.bodyUsed = true; return Promise.resolve().then(() => JSON.parse(this._body)); }
    blob() { return this.text(); }
    arrayBuffer() { return Promise.reject(new TypeError('arrayBuffer() is not supported')); }
    clone() { return new Response(this._body, { status: this.status, statusText: this.statusText, headers: this.headers, url: this.url }); }
  }
  function startFetch(url, init = {}) {
    return new Promise((resolve, reject) => {
      const id = O.fetch(String(url), String(init.method || 'GET'), init.body === undefined ? null : init.body);
      pending.set(id, { resolve, reject });
    });
  }
  global.fetch = (input, init) => startFetch(typeof input === 'object' && input !== null && input.url ? input.url : input, init);

  class XMLHttpRequest extends EventTarget {
    constructor() { super(); this.readyState = 0; this.status = 0; this.statusText = ''; this.responseText = ''; this.response = ''; this.responseType = ''; this.responseURL = ''; this._headers = new Headers(); this.withCredentials = false; this.timeout = 0; this.upload = new EventTarget(); }
    open(method, url) { this._method = method; this._url = url; this._set(1); }
    setRequestHeader() {}
    overrideMimeType() {}
    getResponseHeader(k) { return this._headers.get(k); }
    getAllResponseHeaders() { return [...this._headers].map(([k, v]) => k + ': ' + v).join('\r\n'); }
    abort() { this._aborted = true; }
    _set(s) { this.readyState = s; this.dispatchEvent(new Event('readystatechange')); }
    send(body) {
      startFetch(this._url, { method: this._method, body }).then((r) => {
        if (this._aborted) return;
        this.status = r.status; this.statusText = r.statusText; this.responseURL = r.url; this._headers = r.headers;
        return r.text().then((t) => {
          this.responseText = t;
          this.response = this.responseType === 'json' ? (() => { try { return JSON.parse(t); } catch (_) { return null; } })() : t;
          this._set(4);
          this.dispatchEvent(new ProgressEvent('load'));
          this.dispatchEvent(new ProgressEvent('loadend'));
        });
      }, () => { this._set(4); this.dispatchEvent(new ProgressEvent('error')); this.dispatchEvent(new ProgressEvent('loadend')); });
    }
  }
  for (const t of ['load', 'error', 'loadend', 'readystatechange', 'abort', 'timeout', 'progress']) {
    Object.defineProperty(XMLHttpRequest.prototype, 'on' + t, Object.getOwnPropertyDescriptor(EventTarget.prototype, 'on' + t) || {
      get() { const m = handlerProps.get(this); return (m && m.get(t)) || null; },
      set(fn) { let m = handlerProps.get(this); if (!m) { m = new Map(); handlerProps.set(this, m); } m.set(t, fn); },
    });
  }
  XMLHttpRequest.UNSENT = 0; XMLHttpRequest.OPENED = 1; XMLHttpRequest.DONE = 4;

  // ---------------------------------------------------------------- misc web APIs
  class Storage {
    constructor() { Object.defineProperty(this, '_m', { value: new Map() }); }
    getItem(k) { return this._m.has(String(k)) ? this._m.get(String(k)) : null; }
    setItem(k, v) { this._m.set(String(k), String(v)); }
    removeItem(k) { this._m.delete(String(k)); }
    clear() { this._m.clear(); }
    key(i) { return [...this._m.keys()][i] ?? null; }
    get length() { return this._m.size; }
  }
  class Observer { constructor(cb) { this._cb = cb; } observe() {} unobserve() {} disconnect() {} takeRecords() { return []; } }
  class IntersectionObserver extends Observer {
    // Everything is reported visible once, so lazy loaders do their work.
    observe(el) { setTimeout(() => this._cb([{ target: el, isIntersecting: true, intersectionRatio: 1, boundingClientRect: rect(), intersectionRect: rect(), rootBounds: null, time: O.now() }], this), 0); }
  }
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

  // ---------------------------------------------------------------- window
  const document = wrap(0);
  Object.assign(global, {
    window: global, self: global, top: global, parent: global, frames: global, opener: null, frameElement: null,
    document, Node, Element, CharacterData, Text, Comment, Document, DocumentFragment, EventTarget, Event, CustomEvent,
    UIEvent, MouseEvent, PointerEvent, KeyboardEvent, FocusEvent, InputEvent, ErrorEvent, ProgressEvent, DOMException,
    URL, URLSearchParams, Headers, Response, XMLHttpRequest, Storage, DOMParser,
    MutationObserver: Observer, ResizeObserver: Observer, PerformanceObserver: Observer, IntersectionObserver,
    localStorage: new Storage(), sessionStorage: new Storage(),
    navigator: {
      userAgent: 'Mozilla/5.0 (Windows NT 10.0; Win64; x64) Oxide/0.1', appName: 'Netscape', appVersion: '5.0', platform: 'Win32',
      vendor: '', language: 'en-US', languages: ['en-US', 'en'], onLine: true, cookieEnabled: false, hardwareConcurrency: 4,
      maxTouchPoints: 0, webdriver: false, doNotTrack: '1', sendBeacon: () => true,
      clipboard: { writeText: () => Promise.resolve(), readText: () => Promise.resolve('') },
      serviceWorker: undefined, mediaDevices: undefined,
    },
    screen: { get width() { return O.viewport()[0]; }, get height() { return O.viewport()[1]; }, get availWidth() { return O.viewport()[0]; }, get availHeight() { return O.viewport()[1]; }, colorDepth: 24, pixelDepth: 24 },
    devicePixelRatio: 1, scrollX: 0, scrollY: 0, pageXOffset: 0, pageYOffset: 0, isSecureContext: true, origin: '',
    performance: { now: () => O.now(), timeOrigin: Date.now(), mark() {}, measure() {}, getEntriesByType: () => [], getEntriesByName: () => [] },
    crypto: {
      getRandomValues(a) { for (let i = 0; i < a.length; i++) a[i] = Math.floor(Math.random() * 256); return a; },
      randomUUID() { return 'xxxxxxxx-xxxx-4xxx-yxxx-xxxxxxxxxxxx'.replace(/[xy]/g, (c) => { const r = (Math.random() * 16) | 0; return (c === 'x' ? r : (r & 3) | 8).toString(16); }); },
    },
    structuredClone: (v) => (v === undefined ? undefined : JSON.parse(JSON.stringify(v))),
    scrollTo() {}, scrollBy() {}, scroll() {}, focus() {}, blur() {}, print() {}, stop() {}, postMessage() {},
    alert(m) { O.log('warn', 'alert: ' + m); }, confirm() { return false; }, prompt() { return null; },
    matchMedia(q) { return { matches: O.matchMedia(String(q)), media: String(q), onchange: null, addListener() {}, removeListener() {}, addEventListener() {}, removeEventListener() {} }; },
    getComputedStyle(el) { return new Proxy({}, { get: (_, p) => (p === 'getPropertyValue' ? (k) => (el && el.style ? el.style.getPropertyValue(k) : '') : el && el.style ? el.style[p] : '') }); },
    customElements: { define() {}, get() { return undefined; }, whenDefined: () => Promise.resolve() },
  });
  Object.defineProperty(global, 'innerWidth', { get: () => O.viewport()[0], configurable: true });
  Object.defineProperty(global, 'innerHeight', { get: () => O.viewport()[1], configurable: true });
  Object.defineProperty(global, 'outerWidth', { get: () => O.viewport()[0], configurable: true });
  Object.defineProperty(global, 'outerHeight', { get: () => O.viewport()[1], configurable: true });
  Object.defineProperty(global, 'origin', { get: () => location.origin, configurable: true });
  // Bare `addEventListener(…)` calls in page scripts must still target the window.
  for (const k of ['addEventListener', 'removeEventListener', 'dispatchEvent']) {
    const f = EventTarget.prototype[k];
    global[k] = function (...a) { return f.apply(global, a); };
  }
  for (const n of ['HTMLElement', 'HTMLDivElement', 'HTMLSpanElement', 'HTMLAnchorElement', 'HTMLImageElement', 'HTMLInputElement',
    'HTMLButtonElement', 'HTMLFormElement', 'HTMLScriptElement', 'HTMLStyleElement', 'HTMLLinkElement', 'HTMLBodyElement',
    'HTMLHeadElement', 'HTMLHtmlElement', 'HTMLParagraphElement', 'HTMLUListElement', 'HTMLOListElement', 'HTMLLIElement',
    'HTMLTableElement', 'HTMLTableRowElement', 'HTMLTableCellElement', 'HTMLCanvasElement', 'HTMLVideoElement', 'HTMLAudioElement',
    'HTMLMediaElement', 'HTMLIFrameElement', 'HTMLTextAreaElement', 'HTMLSelectElement', 'HTMLOptionElement',
    'HTMLTemplateElement', 'HTMLLabelElement', 'HTMLHeadingElement', 'HTMLPreElement', 'HTMLMetaElement', 'SVGElement', 'SVGSVGElement'])
    global[n] = Element;
  global.HTMLDocument = Document;

  // ---------------------------------------------------------------- host entry points
  function inputType(el) { return el.tagName === 'INPUT' ? (el.getAttribute('type') || 'text').toLowerCase() : ''; }

  // Checkboxes and radios change state before `click` is dispatched and revert if
  // it's cancelled (HTML "legacy-pre-activation behavior").
  function preActivate(el) {
    const ty = inputType(el);
    if (el.hasAttribute && el.hasAttribute('disabled')) return null;
    if (ty === 'checkbox') {
      const was = el.hasAttribute('checked');
      el.toggleAttribute('checked', !was);
      return { changed: true, undo() { el.toggleAttribute('checked', was); } };
    }
    if (ty === 'radio') {
      if (el.hasAttribute('checked')) return { changed: false, undo() {} };
      const name = el.getAttribute('name');
      const scope = el.form || document;
      const group = name ? scope.querySelectorAll('input[type=radio]').filter((r) => r.getAttribute('name') === name && r !== el) : [];
      const prev = group.filter((r) => r.hasAttribute('checked'));
      for (const r of prev) r.removeAttribute('checked');
      el.setAttribute('checked', '');
      return { changed: true, undo() { el.removeAttribute('checked'); for (const r of prev) r.setAttribute('checked', ''); } };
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
      if (!name || c.hasAttribute('disabled')) continue;
      const t = c.tagName;
      const ty = inputType(c);
      if (t === 'BUTTON' || ['submit', 'button', 'reset', 'image'].includes(ty)) {
        if (c === submitter) out.push([name, c.getAttribute('value') ?? '']);
        continue;
      }
      if (ty === 'checkbox' || ty === 'radio') {
        if (c.hasAttribute('checked')) out.push([name, c.getAttribute('value') ?? 'on']);
        continue;
      }
      if (ty === 'file') continue;
      if (t === 'SELECT') {
        const sel = c.querySelectorAll('option').filter((o) => o.hasAttribute('selected'));
        const opts = sel.length ? sel : c.querySelectorAll('option').slice(0, c.hasAttribute('multiple') ? 0 : 1);
        for (const o of opts) out.push([name, o.value]);
        continue;
      }
      out.push([name, c.value]);
    }
    return out;
  }

  function submitForm(form, submitter) {
    if (!form) return;
    const ev = new Event('submit', { bubbles: true, cancelable: true });
    ev.submitter = submitter || null;
    ev.isTrusted = true;
    if (!dispatch(form, ev)) return;
    doSubmit(form, submitter);
  }

  function doSubmit(form, submitter) {
    const attr = (n) => (submitter && submitter.getAttribute('form' + n)) || form.getAttribute(n);
    const method = (attr('method') || 'get').toLowerCase();
    if (method === 'dialog') return;
    if (method !== 'get') {
      console.warn('Oxide: ' + method.toUpperCase() + ' form submission is not supported yet');
      return;
    }
    const params = new URLSearchParams();
    for (const [k, v] of formEntries(form, submitter)) params.append(k, v);
    const base = O.resolve(attr('action') || location.href).split('#')[0].split('?')[0];
    O.navigate(base + '?' + params.toString());
  }

  function resetForm(form) {
    for (const c of form.querySelectorAll('input, textarea')) O.setValue(c.__id, c.defaultValue);
    form.dispatchEvent(new Event('reset', { bubbles: true }));
  }

  // Focus changes with their events; `change` fires on the field being left if edited.
  function doFocus(el, visible) {
    const oldId = O.focused();
    const old = oldId === null ? null : wrap(oldId);
    if (old === el) { if (el) O.setFocus(el.__id, !!visible); return; }
    if (old) {
      if (O.takeChanged(old.__id)) dispatch(old, new Event('change', { bubbles: true }));
      O.setFocus(-1, false);
      dispatch(old, new FocusEvent('blur', { relatedTarget: el, view: global }));
      dispatch(old, new FocusEvent('focusout', { bubbles: true, relatedTarget: el, view: global }));
    }
    if (el) {
      O.setFocus(el.__id, !!visible);
      dispatch(el, new FocusEvent('focus', { relatedTarget: old, view: global }));
      dispatch(el, new FocusEvent('focusin', { bubbles: true, relatedTarget: old, view: global }));
    }
  }

  function dispatchActivation(el, ev) {
    const pre = preActivate(el);
    const proceed = dispatch(el, ev);
    if (!proceed) { if (pre) pre.undo(); return; }
    if (pre && pre.changed) {
      dispatch(el, new InputEvent('input', { bubbles: true }));
      dispatch(el, new Event('change', { bubbles: true }));
    }
    // Default action of the nearest element with activation behavior.
    for (let e = el; e && e.nodeType === 1; e = e.parentElement) {
      const ty = inputType(e);
      if (e.tagName === 'BUTTON' || ['submit', 'reset', 'image'].includes(ty)) {
        if (e.hasAttribute('disabled')) return;
        const bt = e.tagName === 'BUTTON' ? (e.getAttribute('type') || 'submit').toLowerCase() : ty;
        if (bt === 'submit' || bt === 'image') submitForm(e.form, e);
        else if (bt === 'reset' && e.form) resetForm(e.form);
        return;
      }
      if (e.tagName === 'LABEL') {
        const c = labelControl(e);
        if (c && c !== el && !c.contains(el)) {
          if (O.isTextField(c.__id)) doFocus(c, false); else c.click();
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
        } else if (!href.startsWith('#')) {
          O.navigate(href);
        } else {
          O.setUrl(href);
        }
        return;
      }
    }
  }
  global.__oxide_dispatchClick = (id) => {
    const el = wrap(id);
    if (!el) return;
    for (const type of ['pointerdown', 'mousedown', 'pointerup', 'mouseup']) {
      const e = new MouseEvent(type, { bubbles: true, cancelable: true, view: global, button: 0 });
      e.isTrusted = true;
      dispatch(el, e);
    }
    const ev = new MouseEvent('click', { bubbles: true, cancelable: true, view: global, button: 0, detail: 1 });
    ev.isTrusted = true;
    dispatchActivation(el, ev);
  };
  function trusted(ev) { ev.isTrusted = true; return ev; }
  global.__oxide_click = (id) => {
    const el = wrap(id);
    if (el) dispatchActivation(el, trusted(new MouseEvent('click', { bubbles: true, cancelable: true, view: global, button: 0, detail: 1 })));
  };
  // `down` / `up` → whether the default action may proceed.
  global.__oxide_pointer = (kind, id, button) => {
    const el = wrap(id);
    if (!el) return true;
    const init = { bubbles: true, cancelable: true, view: global, button, buttons: kind === 'down' ? 1 : 0 };
    const a = dispatch(el, trusted(new PointerEvent('pointer' + kind, init)));
    const b = dispatch(el, trusted(new MouseEvent('mouse' + kind, init)));
    return a && b;
  };
  global.__oxide_hover = (oldId, newId) => {
    const from = oldId === null ? null : wrap(oldId);
    const to = newId === null ? null : wrap(newId);
    const chain = (n) => { const out = []; for (let e = n; e && e.nodeType === 1; e = e.parentElement) out.push(e); return out; };
    const a = chain(from), b = chain(to);
    if (from) {
      dispatch(from, trusted(new MouseEvent('mouseout', { bubbles: true, view: global, relatedTarget: to })));
      dispatch(from, trusted(new PointerEvent('pointerout', { bubbles: true, view: global, relatedTarget: to })));
      for (const e of a) if (!b.includes(e)) dispatch(e, trusted(new MouseEvent('mouseleave', { view: global, relatedTarget: to })));
    }
    if (to) {
      dispatch(to, trusted(new MouseEvent('mouseover', { bubbles: true, view: global, relatedTarget: from })));
      dispatch(to, trusted(new PointerEvent('pointerover', { bubbles: true, view: global, relatedTarget: from })));
      for (const e of b.slice().reverse()) if (!a.includes(e)) dispatch(e, trusted(new MouseEvent('mouseenter', { view: global, relatedTarget: from })));
    }
  };
  global.__oxide_focus = (id, visible) => doFocus(id === null ? null : wrap(id), visible);
  // → whether the default action may proceed.
  global.__oxide_key = (type, id, key, code, shiftKey, ctrlKey, altKey, metaKey, repeat) => {
    const el = id === null ? document : wrap(id);
    const ev = trusted(new KeyboardEvent(type, { bubbles: true, cancelable: true, view: global, key, code, shiftKey, ctrlKey, altKey, metaKey, repeat }));
    // Legacy fields some pages still read.
    const kc = key.length === 1 ? key.toUpperCase().charCodeAt(0) : ({ Enter: 13, Tab: 9, Escape: 27, Backspace: 8, Delete: 46, ArrowLeft: 37, ArrowUp: 38, ArrowRight: 39, ArrowDown: 40, ' ': 32 })[key] || 0;
    ev.keyCode = ev.which = kc;
    ev.charCode = type === 'keypress' && key.length === 1 ? key.charCodeAt(0) : 0;
    return dispatch(el, ev);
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
    if (stage === 'interactive') dispatch(document, new Event('DOMContentLoaded', { bubbles: true }));
    if (stage === 'complete') { dispatch(global, new Event('load')); dispatch(global, new Event('pageshow')); }
  };
  global.__oxide_resize = () => dispatch(global, new Event('resize'));
  global.__oxide_fetchDone = (id, ok, status, statusText, url, body, headers) => {
    const p = pending.get(id);
    if (!p) return;
    pending.delete(id);
    if (!ok) { p.reject(new TypeError('Failed to fetch: ' + status)); return; }
    const h = [];
    for (let i = 0; i + 1 < headers.length; i += 2) h.push([headers[i], headers[i + 1]]);
    p.resolve(new Response(body, { status, statusText, url, headers: h }));
  };
})(globalThis);
