'use strict';

// The CSS Object Model: `style.sheet`, `document.styleSheets`, `new CSSStyleSheet()`,
// `adoptedStyleSheets` and `document.fonts`. Evaluated before the prelude, which calls it.
//
// Rules are kept as text and only taken apart when a script looks at them. What a script
// changes goes back to the document as text, once per task, and the browser restyles.
globalThis.__oxide_cssom = function (env) {
  const { O, wrap, dispatch, trusted, accessor, declaration, document, DOMException, EventTarget, Event, H, Document, ShadowRoot, URL } = env;
  const syntaxError = (what) => new DOMException(`Failed to parse the rule '${what}'.`, 'SyntaxError');
  const hidden = (o, props) => { for (const k in props) Object.defineProperty(o, k, { value: props[k], writable: true, configurable: true }); return o; };
  const tag = (C, name) => Object.defineProperty(C.prototype, Symbol.toStringTag, { value: name, configurable: true });

  // ---------------------------------------------------------------- media lists
  class MediaList {
    get mediaText() { return this._get(); }
    set mediaText(v) { this._set(O.mediaText(String(v ?? ''))); }
    _list() { const t = this._get(); return t ? t.split(/\s*,\s*/) : []; }
    get length() { return this._list().length; }
    item(i) { return this._list()[i] ?? null; }
    appendMedium(m) { const l = this._list(); m = O.mediaText(String(m)); if (!l.includes(m)) this._set([...l, m].join(', ')); }
    deleteMedium(m) {
      const l = this._list(), i = l.indexOf(O.mediaText(String(m)));
      if (i < 0) throw new DOMException('The medium was not found.', 'NotFoundError');
      l.splice(i, 1);
      this._set(l.join(', '));
    }
    toString() { return this.mediaText; }
    [Symbol.iterator]() { return this._list()[Symbol.iterator](); }
  }
  const mediaList = (get, set) => hidden(Object.create(MediaList.prototype), { _get: get, _set: set });

  // ---------------------------------------------------------------- rules
  class CSSRuleList extends Array {
    static get [Symbol.species]() { return Array; }
    item(i) { return this[i >>> 0] ?? null; }
  }
  tag(CSSRuleList, 'CSSRuleList');

  class CSSRule {
    get type() { return 0; }
    get cssText() { return this._css(); }
    set cssText(_) {}
    get parentRule() { return this._parent || null; }
    get parentStyleSheet() { return this._sheet || null; }
    // The rule as text: as written until something in it changed.
    _css() { return this._block === null ? this._prelude + ';' : this._prelude + ' { ' + this._body() + ' }'; }
    _body() { return this._block; }
    _touch() { if (this._sheet) this._sheet._touch(); }
  }
  ['STYLE', 'CHARSET', 'IMPORT', 'MEDIA', 'FONT_FACE', 'PAGE', 'KEYFRAMES', 'KEYFRAME', 'MARGIN', 'NAMESPACE', 'COUNTER_STYLE', 'SUPPORTS'].forEach((n, i) => {
    for (const o of [CSSRule, CSSRule.prototype]) Object.defineProperty(o, n + '_RULE', { value: i + 1, enumerable: true });
  });

  function makeRule(prelude, block, sheet, parent) {
    const at = /^@(-(?:webkit|moz|ms|o)-)?([\w-]+)/.exec(prelude);
    let C = CSSStyleRule;
    if (parent instanceof CSSKeyframesRule) C = CSSKeyframeRule;
    else if (at) C = atRules[at[2].toLowerCase()] || CSSRule;
    if (C === CSSLayerBlockRule && block === null) C = CSSLayerStatementRule;
    return hidden(Object.create(C.prototype), { _prelude: prelude, _block: block, _sheet: sheet, _parent: parent });
  }
  // `text` as one rule. Selectors Oxide's own cascade doesn't know are let through (they
  // match nothing): pages insert rules for other engines' pseudo-elements too.
  function oneRule(text, sheet, parent) {
    const rules = O.cssRules(String(text), false);
    if (rules.length !== 1) throw syntaxError(text);
    const [prelude, block] = rules[0];
    if (!prelude || (block === null && prelude[0] !== '@') || (/^@import\b/i.test(prelude) && (parent || sheet._constructed))) throw syntaxError(text);
    return makeRule(prelude, block, sheet, parent);
  }
  // `insertRule` / `deleteRule`, for sheets and rules that hold rules.
  function insertInto(owner, list, text, index, sheet, parent) {
    index = index >>> 0;
    if (index > list.length) throw new DOMException(`The index provided (${index}) is larger than the maximum index (${list.length}).`, 'IndexSizeError');
    list.splice(index, 0, oneRule(text, sheet, parent));
    owner._touch();
    return index;
  }
  function deleteFrom(owner, list, index) {
    index = index >>> 0;
    if (index >= list.length) throw new DOMException(`The index provided (${index}) is larger than the maximum index (${list.length - 1}).`, 'IndexSizeError');
    const [r] = list.splice(index, 1);
    r._sheet = r._parent = null;
    owner._touch();
  }
  const childRules = (rule, nested) => {
    if (!rule._rules) {
      const list = Object.setPrototypeOf(O.cssRules(rule._block, nested).map(([p, b]) => makeRule(p, b, rule._sheet, rule)), CSSRuleList.prototype);
      hidden(rule, { _rules: list });
    }
    return rule._rules;
  };

  // A rule whose block holds declarations.
  function styleOfRule(rule) {
    if (!rule._style) {
      let own = rule._block;
      // Nested rules are kept apart from the declarations.
      const nested = childRules(rule, true);
      if (nested.length) own = withoutRules(own);
      hidden(rule, { _own: own });
      hidden(rule, { _style: declaration(() => rule._own, (t) => { rule._own = t; rule._touch(); }, rule) });
    }
    return rule._style;
  }
  function withoutRules(text) {
    for (const [p, b] of O.cssRules(text, true)) {
      const at = text.indexOf(p);
      const end = b === null ? at + p.length : text.indexOf('}', text.indexOf(b, at + p.length) + b.length);
      text = text.slice(0, at) + text.slice(end + 1);
    }
    return text;
  }
  class CSSGroupingRule extends CSSRule {
    get cssRules() { return childRules(this, false); }
    insertRule(text, index = 0) { return insertInto(this, this.cssRules, text, index, this._sheet, this); }
    deleteRule(index) { deleteFrom(this, this.cssRules, index); }
    _body() { return this._rules ? this._rules.map((r) => r._css()).join('\n') : this._block; }
  }
  class CSSStyleRule extends CSSGroupingRule {
    get type() { return 1; }
    get selectorText() { return this._prelude; }
    set selectorText(v) { v = String(v).trim(); if (O.matches(0, v) === null) return; this._prelude = v; this._touch(); }
    get style() { return styleOfRule(this); }
    set style(v) { this.style.cssText = v; }
    get cssRules() { return childRules(this, true); }
    _body() {
      if (!this._style && !this._rules) return this._block;
      const own = styleOfRule(this) && this._own.trim();
      return [own && !own.endsWith(';') ? own + ';' : own, ...this._rules.map((r) => r._css())].filter(Boolean).join(' ');
    }
  }
  const condition = (rule) => rule._prelude.replace(/^@[\w-]+\s*/, '');
  class CSSConditionRule extends CSSGroupingRule { get conditionText() { return condition(this); } }
  class CSSMediaRule extends CSSConditionRule {
    get type() { return 4; }
    get conditionText() { return this.media.mediaText; }
    get media() {
      if (!this._media) hidden(this, { _media: mediaList(() => O.mediaText(condition(this)), (t) => { this._prelude = '@media ' + t; this._touch(); }) });
      return this._media;
    }
    set media(v) { this.media.mediaText = v; }
  }
  class CSSSupportsRule extends CSSConditionRule { get type() { return 12; } }
  class CSSContainerRule extends CSSConditionRule {}
  class CSSLayerBlockRule extends CSSGroupingRule { get name() { return condition(this); } }
  class CSSLayerStatementRule extends CSSRule { get nameList() { return Object.freeze(condition(this).split(/\s*,\s*/)); } }
  class CSSImportRule extends CSSRule {
    get type() { return 3; }
    get href() { const m = /^@import\s+(?:url\(\s*)?(["']?)(.*?)\1\s*(?:\)|\s|$)/i.exec(this._prelude); return m ? m[2] : ''; }
    get media() { return mediaList(() => O.mediaText(condition(this).replace(/^(?:url\([^)]*\)|"[^"]*"|'[^']*')\s*/i, '')), () => {}); }
    get styleSheet() { return null; }
  }
  class CSSFontFaceRule extends CSSRule {
    get type() { return 5; }
    get style() { return styleOfRule(this); }
    _body() { return this._style ? this._own : this._block; }
  }
  class CSSPageRule extends CSSRule { get type() { return 6; } get selectorText() { return condition(this); } get style() { return styleOfRule(this); } _body() { return this._style ? this._own : this._block; } }
  class CSSNamespaceRule extends CSSRule { get type() { return 10; } }
  class CSSPropertyRule extends CSSRule { get name() { return condition(this); } }
  class CSSCounterStyleRule extends CSSRule {
    get type() { return 11; }
    get name() { return O.counterStyleName(condition(this)); }
    set name(v) { v = O.counterStyleName(String(v)); if (v !== null) { this._prelude = '@counter-style ' + v; this._touch(); } }
    _body() { return O.counterStyle(this._block).map(([n, v]) => `${n}: ${v};`).join(' '); }
    _css() { return `@counter-style ${this.name} { ${this._body()} }`; }
  }
  for (const [key, name] of Object.entries({
    system: 'system', symbols: 'symbols', additiveSymbols: 'additive-symbols', negative: 'negative', prefix: 'prefix', suffix: 'suffix',
    range: 'range', pad: 'pad', speakAs: 'speak-as', fallback: 'fallback',
  })) {
    const own = (rule) => new Map(O.counterStyle(rule._block));
    Object.defineProperty(CSSCounterStyleRule.prototype, key, {
      enumerable: true, configurable: true,
      get() { return own(this).get(name) || ''; },
      set(v) {
        const now = own(this), next = O.counterStyle(`${name}: ${v}`);
        if (next.length !== 1 || next[0][0] !== name) return;
        const kind = (s) => (s || 'symbolic').split(' ')[0];
        const system = kind(now.get('system')), [, value] = next[0];
        // What the style is can't change, nor may it end up without symbols it needs.
        if (key === 'system' && kind(value) !== system) return;
        if (system === 'extends' && (key === 'symbols' || key === 'additiveSymbols')) return;
        if (key === 'symbols' && (system === 'numeric' || system === 'alphabetic') && value.split(' ').length < 2) return;
        now.set(name, value);
        this._block = [...now].map(([n, t]) => `${n}: ${t};`).join(' ');
        this._touch();
      },
    });
  }
  class CSSKeyframesRule extends CSSRule {
    get type() { return 7; }
    get name() { return condition(this).replace(/^["']|["']$/g, ''); }
    set name(v) { this._prelude = '@keyframes ' + v; this._touch(); }
    get cssRules() { return childRules(this, false); }
    get length() { return this.cssRules.length; }
    appendRule(text) { this.cssRules.push(oneRule(text, this._sheet, this)); this._touch(); }
    findRule(key) { return this.cssRules.findLast((r) => r.keyText === keyframe(key)) || null; }
    deleteRule(key) { const i = this.cssRules.indexOf(this.findRule(key)); if (i >= 0) deleteFrom(this, this.cssRules, i); }
    _body() { return this._rules ? this._rules.map((r) => r._css()).join('\n') : this._block; }
  }
  const keyframe = (k) => String(k).trim().toLowerCase().split(/\s*,\s*/).map((x) => (x === 'from' ? '0%' : x === 'to' ? '100%' : x)).join(', ');
  class CSSKeyframeRule extends CSSRule {
    get type() { return 8; }
    get keyText() { return keyframe(this._prelude); }
    set keyText(v) { this._prelude = String(v); this._touch(); }
    get style() { return styleOfRule(this); }
    _body() { return this._style ? this._own : this._block; }
  }
  const atRules = {
    __proto__: null, media: CSSMediaRule, supports: CSSSupportsRule, container: CSSContainerRule, layer: CSSLayerBlockRule, import: CSSImportRule,
    'font-face': CSSFontFaceRule, keyframes: CSSKeyframesRule, page: CSSPageRule, namespace: CSSNamespaceRule, property: CSSPropertyRule,
    'counter-style': CSSCounterStyleRule,
  };

  // ---------------------------------------------------------------- sheets
  const changed = new Set(); // sheets whose rules changed since the last flush
  const readopted = new Set(); // roots whose adoptedStyleSheets changed
  let flushQueued = false;
  function queueFlush() {
    if (flushQueued) return;
    flushQueued = true;
    Promise.resolve().then(flush);
  }
  // Hands changes to the document. Also called before anything reads computed styles.
  function flush() {
    flushQueued = false;
    if (changed.size) { const all = [...changed]; changed.clear(); for (const s of all) s._store(); }
    if (readopted.size) { const all = [...readopted]; readopted.clear(); for (const root of all) storeAdopted(root); }
  }

  const storeAdopted = (root) => O.setAdoptedSheets(root.__oxideId, [...adoptedOf(root).list.map((s) => s._constructed), ...(root === document && faceSheet ? [faceSheet] : [])]);

  let nextSheet = 1;
  class StyleSheet {
    get type() { return 'text/css'; }
    get href() { return this._href || null; }
    get ownerNode() { return this._owner || null; }
    get parentStyleSheet() { return null; }
    get title() { return (this._owner && this._owner.getAttribute('title')) || null; }
    get disabled() { return this._disabled; }
    set disabled(v) { v = !!v; if (v !== this._disabled) { this._disabled = v; this._touch(); } }
    get media() {
      if (!this._mediaList) {
        const owner = this._owner;
        hidden(this, { _mediaList: owner
          ? mediaList(() => O.mediaText(owner.getAttribute('media') || ''), (t) => owner.setAttribute('media', t))
          : mediaList(() => this._mediaText, (t) => { this._mediaText = t; this._touch(); }) });
      }
      return this._mediaList;
    }
    set media(v) { this.media.mediaText = v; }
  }
  class CSSStyleSheet extends StyleSheet {
    constructor(options = {}) {
      super();
      const media = options && options.media;
      hidden(this, { _disabled: !!(options && options.disabled), _mediaText: media ? O.mediaText(String(media.mediaText ?? media)) : '', _constructed: nextSheet++, _text: '' });
      O.setConstructedSheet(this._constructed, '');
    }
    get cssRules() {
      if (!this._rules) {
        let text = this._text;
        if (this._owner && this._href) {
          const loaded = O.sheetText(this._href);
          if (new URL(loaded ? loaded[0] : this._href).origin !== env.location.origin)
            throw new DOMException("Failed to read the 'cssRules' property from 'CSSStyleSheet': Cannot access rules", 'SecurityError');
          text = loaded ? loaded[1] : '';
        }
        hidden(this, { _rules: Object.setPrototypeOf(O.cssRules(text, false).map(([p, b]) => makeRule(p, b, this, null)), CSSRuleList.prototype) });
      }
      return this._rules;
    }
    get rules() { return this.cssRules; }
    get ownerRule() { return null; }
    insertRule(text, index = 0) { return insertInto(this, this.cssRules, text, index, this, null); }
    deleteRule(index) { deleteFrom(this, this.cssRules, index); }
    addRule(selector, style, index) { this.insertRule(`${selector} { ${style} }`, index ?? this.cssRules.length); return -1; }
    removeRule(index = 0) { this.deleteRule(index); }
    replaceSync(text) {
      if (!this._constructed) throw new DOMException("Can't call replaceSync on non-constructed CSSStyleSheets.", 'NotAllowedError');
      // `@import` isn't allowed in constructed sheets: such rules are dropped.
      const rules = O.cssRules(String(text), false).filter(([p]) => !/^@import\b/i.test(p));
      hidden(this, { _rules: Object.setPrototypeOf(rules.map(([p, b]) => makeRule(p, b, this, null)), CSSRuleList.prototype) });
      this._touch();
    }
    replace(text) {
      try { this.replaceSync(text); return Promise.resolve(this); } catch (e) { return Promise.reject(e); }
    }
    _touch() { changed.add(this); queueFlush(); }
    _store() {
      let text = '';
      if (!this._disabled) {
        text = this._rules || !this._href ? this.cssRules.map((r) => r._css()).join('\n') : null;
        // A link's sheet was only switched back on.
        if (text === null) { const loaded = O.sheetText(this._href); text = loaded ? loaded[1] : ''; }
      }
      if (this._constructed) { O.setConstructedSheet(this._constructed, this._mediaText && text ? `@media ${this._mediaText} {${text}}` : text); return; }
      if (ownedSheets.get(this._owner) !== this) return;
      if (this._href) {
        // The rules lose their file: its relative URLs are written out.
        const base = (O.sheetText(this._href) || [this._href])[0];
        text = text.replace(/url\(\s*(["']?)(?!data:|#)([^"')]+)\1\s*\)/gi, (all, q, u) => { const abs = URL.parse(u.trim(), base); return abs ? `url("${abs.href}")` : all; });
      }
      O.setSheetText(this._owner.__oxideId, text);
    }
  }
  tag(StyleSheet, 'StyleSheet'); tag(CSSStyleSheet, 'CSSStyleSheet');

  // The sheet of a <style> or <link>: a new one when the text or the URL changes.
  const ownedSheets = new WeakMap(); // element -> sheet
  function sheetOf(el) {
    const id = el.__oxideId;
    if (!O.isConnected(id)) return null;
    const old = ownedSheets.get(el);
    let href = null, source = '';
    if (O.nodeName(id) === 'STYLE') {
      const type = O.getAttr(id, 'type');
      if (type && !/^text\/css$/i.test(type.trim())) return null;
      source = O.text(id);
    } else {
      href = O.linkSheet(id);
      if (href === null) return null;
    }
    if (old && old._href === href && old._source === source) return old;
    const s = hidden(Object.create(CSSStyleSheet.prototype), { _disabled: false, _mediaText: '', _owner: el, _href: href, _source: source, _text: source, _constructed: 0 });
    ownedSheets.set(el, s);
    return s;
  }
  class StyleSheetList extends Array {
    static get [Symbol.species]() { return Array; }
    item(i) { return this[i >>> 0] ?? null; }
  }
  tag(StyleSheetList, 'StyleSheetList');
  const sheet = accessor(function () { return sheetOf(this); });
  Object.defineProperty(H.HTMLStyleElement.prototype, 'sheet', sheet);
  Object.defineProperty(H.HTMLLinkElement.prototype, 'sheet', sheet);
  Object.defineProperty(H.HTMLStyleElement.prototype, 'disabled', accessor(
    function () { const s = sheetOf(this); return !!s && s.disabled; }, function (v) { const s = sheetOf(this); if (s) s.disabled = v; }));

  // `adoptedStyleSheets` is an array that can also be changed in place.
  const adopted = new WeakMap(); // root -> { list, proxy }
  function checkSheet(s) {
    if (!(s instanceof CSSStyleSheet)) throw new TypeError("Failed to convert value to 'CSSStyleSheet'.");
    if (!s._constructed) throw new DOMException("Can't adopt non-constructed stylesheets.", 'NotAllowedError');
    return s;
  }
  function adoptedOf(root) {
    let a = adopted.get(root);
    if (!a) {
      const list = [];
      const sync = () => { readopted.add(root); queueFlush(); };
      a = { list, proxy: new Proxy(list, {
        set(t, k, v) { if (typeof k === 'string' && /^\d+$/.test(k)) checkSheet(v); t[k] = v; sync(); return true; },
        deleteProperty(t, k) { delete t[k]; sync(); return true; },
      }) };
      adopted.set(root, a);
    }
    return a;
  }
  for (const C of [Document, ShadowRoot])
    Object.defineProperties(C.prototype, {
      styleSheets: accessor(function () {
        return Object.setPrototypeOf(O.sheetOwners(this.__oxideId).map((id) => sheetOf(wrap(id))).filter(Boolean), StyleSheetList.prototype);
      }),
      adoptedStyleSheets: accessor(function () { return adoptedOf(this).proxy; }, function (v) {
        const next = [...v].map(checkSheet);
        const { proxy } = adoptedOf(this);
        proxy.length = 0;
        proxy.push(...next);
      }),
    });

  // ---------------------------------------------------------------- fonts
  // `document.fonts`: the page's @font-face rules, and faces scripts make. Scripts'
  // faces reach the page through a stylesheet of their own.
  const faceDescriptors = { style: 'font-style', weight: 'font-weight', stretch: 'font-stretch', unicodeRange: 'unicode-range', display: 'font-display', featureSettings: 'font-feature-settings' };
  const faceDefaults = { style: 'normal', weight: 'normal', stretch: 'normal', unicodeRange: 'U+0-10FFFF', display: 'auto', featureSettings: 'normal' };
  const unquote = (s) => String(s).trim().replace(/^(["'])(.*)\1$/, '$2');
  class FontFace {
    constructor(family, source, descriptors = {}) {
      let resolve, reject;
      const loaded = new Promise((a, b) => { resolve = a; reject = b; });
      loaded.catch(() => {});
      hidden(this, { _loaded: loaded, _resolve: resolve, _reject: reject, _status: 'unloaded', _src: '' });
      this.family = String(family);
      for (const k in faceDescriptors) this[k] = String((descriptors && descriptors[k]) ?? faceDefaults[k]);
      if (typeof source === 'string') this._src = source;
      else {
        const b = source instanceof ArrayBuffer ? new Uint8Array(source) : new Uint8Array(source.buffer, source.byteOffset, source.byteLength);
        this._src = `url(data:font/ttf;base64,${env.base64(b)})`;
        this.load();
      }
    }
    get status() { return this._status; }
    get loaded() { return this._loaded; }
    // Loading fetches the first source the browser would use, which also says whether it can.
    load() {
      if (this._status !== 'unloaded') return this._loaded;
      this._status = 'loading';
      const url = /url\(\s*(["']?)(.*?)\1\s*\)/i.exec(this._src);
      const got = !url ? Promise.reject(new Error()) : /^data:/i.test(url[2]) ? Promise.resolve() : env.fetch(new URL(url[2], O.baseUrl()).href).then((r) => { if (!r.ok) throw new Error(); });
      got.then(
        () => { this._status = 'loaded'; this._resolve(this); },
        () => { this._status = 'error'; this._reject(new DOMException('A network error occurred.', 'NetworkError')); });
      return this._loaded;
    }
    _rule() {
      let css = `@font-face { font-family: ${JSON.stringify(unquote(this.family))}; src: ${this._src};`;
      for (const k in faceDescriptors) if (this[k] !== faceDefaults[k]) css += ` ${faceDescriptors[k]}: ${this[k]};`;
      return css + ' }';
    }
  }
  const pageFaces = new Map(); // descriptors as text -> the FontFace of a rule
  function facesOfRules() {
    flush();
    const out = [];
    for (const flat of O.fontFaces()) {
      const key = JSON.stringify(flat);
      const d = {};
      for (let i = 0; i < flat.length; i += 2) d[flat[i]] = flat[i + 1];
      if (!d.src || !d['font-family'] || scriptFaces.has(key)) continue;
      let f = pageFaces.get(key);
      if (!f) {
        const init = {};
        for (const k in faceDescriptors) if (d[faceDescriptors[k]]) init[k] = d[faceDescriptors[k]];
        f = new FontFace(unquote(d['font-family']), d.src, init);
        pageFaces.set(key, f);
      }
      out.push(f);
    }
    return out;
  }
  const added = new Set(); // faces scripts added
  const scriptFaces = new Set(); // the same as `O.fontFaces` lists them
  let faceSheet = null;
  function syncFaces() {
    if (!faceSheet) faceSheet = nextSheet++;
    const css = [...added].map((f) => f._rule()).join('\n');
    scriptFaces.clear();
    O.setConstructedSheet(faceSheet, '');
    const before = new Set(O.fontFaces().map((f) => JSON.stringify(f)));
    O.setConstructedSheet(faceSheet, css);
    storeAdopted(document);
    for (const f of O.fontFaces()) { const k = JSON.stringify(f); if (!before.has(k)) scriptFaces.add(k); }
  }
  // The families, the weight and the slant a `font` shorthand names.
  function wantedFont(font) {
    const m = /^(.*?)(?:^|\s)[\d.]+(?:px|pt|em|rem|%|vw|vh)(?:\/\S+)?\s+(.+)$/i.exec(String(font).trim());
    if (!m) throw new DOMException(`Could not resolve '${font}' as a font.`, 'SyntaxError');
    return {
      families: m[2].split(',').map((f) => unquote(f).toLowerCase()),
      weight: weightsOf(/(?:^|\s)(bold|\d{1,4})(?=\s|$)/i.exec(m[1])?.[1] ?? '')[0],
      italic: /italic|oblique/i.test(m[1]),
    };
  }
  const weightsOf = (s) => {
    const all = (String(s).toLowerCase().replace(/bold/g, '700').match(/\d+(?:\.\d+)?/g) || ['400']).map(Number);
    return [Math.min(all[0], all.at(-1)), Math.max(all[0], all.at(-1))];
  };
  // How far a face is from what is asked for, in the order of CSS Fonts 5.2.
  function weightApart([low, high], want) {
    const near = Math.min(Math.max(want, low), high), off = Math.abs(near - want);
    if (!off) return 0;
    if (want >= 400 && want <= 500) return near > want ? (near <= 500 ? off : 2000 + off) : 1000 + off;
    return (want < 400 ? near < want : near > want) ? off : 1000 + off;
  }
  function isForText(face, text) {
    const ranges = [...String(face.unicodeRange).matchAll(/u\+([0-9a-f?]+)(?:-([0-9a-f]+))?/gi)]
      .map(([, a, b]) => [parseInt(a.replace(/\?/g, '0'), 16), parseInt(b ?? a.replace(/\?/g, 'f'), 16)]);
    return !ranges.length || [...text].some((c) => ranges.some(([a, b]) => c.codePointAt(0) >= a && c.codePointAt(0) <= b));
  }
  class FontFaceSet extends EventTarget {
    _all() { return [...facesOfRules(), ...added]; }
    get size() { return this._all().length; }
    get status() { return this._all().some((f) => f._status === 'loading') ? 'loading' : 'loaded'; }
    get ready() { return env.loaded().then(() => Promise.allSettled(this._all().filter((f) => f._status === 'loading').map((f) => f._loaded))).then(() => env.fontsThere()).then(() => this); }
    add(f) { if (!(f instanceof FontFace)) throw new TypeError("parameter 1 is not of type 'FontFace'."); if (!added.has(f)) { added.add(f); syncFaces(); } return this; }
    delete(f) { const had = added.delete(f); if (had) syncFaces(); return had; }
    clear() { if (added.size) { added.clear(); syncFaces(); } }
    has(f) { return this._all().includes(f); }
    // The faces a text in `font` would use.
    _matching(font, text = ' ') {
      const { families, weight, italic } = wantedFont(font);
      const all = this._all();
      return families.flatMap((name) => {
        const rank = (f) => (/italic|oblique/i.test(f.style) === italic ? 0 : 10000) + weightApart(weightsOf(f.weight), weight);
        const own = all.filter((f) => unquote(f.family).toLowerCase() === name);
        const best = Math.min(...own.map(rank));
        return own.filter((f) => rank(f) === best && isForText(f, String(text)));
      });
    }
    check(font, text) { return this._matching(font, text).every((f) => f._status === 'loaded'); }
    load(font, text) {
      try {
        const faces = this._matching(font, text);
        const waiting = faces.filter((f) => f._status !== 'loaded');
        if (waiting.length) dispatch(this, trusted(new Event('loading')));
        return Promise.all(faces.map((f) => f.load())).then((l) => (l.length ? env.fontsThere().then(() => l) : l)).then(
          (l) => { if (waiting.length) dispatch(this, trusted(Object.assign(new Event('loadingdone'), { fontfaces: waiting }))); return l; },
          (e) => { dispatch(this, trusted(Object.assign(new Event('loadingerror'), { fontfaces: waiting }))); throw e; });
      } catch (e) { return Promise.reject(e); }
    }
    forEach(f, thisArg) { for (const x of this._all()) f.call(thisArg, x, x, this); }
    keys() { return this._all()[Symbol.iterator](); }
    values() { return this._all()[Symbol.iterator](); }
    entries() { return this._all().map((f) => [f, f])[Symbol.iterator](); }
    [Symbol.iterator]() { return this.values(); }
  }
  for (const t of ['loading', 'loadingdone', 'loadingerror']) env.eventHandler(FontFaceSet.prototype, t);

  return {
    flush,
    fonts: new FontFaceSet(),
    globals: {
      MediaList, CSSRule, CSSRuleList, CSSGroupingRule, CSSStyleRule, CSSConditionRule, CSSMediaRule, CSSSupportsRule, CSSContainerRule, CSSLayerBlockRule,
      CSSLayerStatementRule, CSSImportRule, CSSFontFaceRule, CSSPageRule, CSSNamespaceRule, CSSPropertyRule, CSSCounterStyleRule, CSSKeyframesRule, CSSKeyframeRule,
      StyleSheet, CSSStyleSheet, StyleSheetList, FontFace, FontFaceSet,
    },
  };
};
