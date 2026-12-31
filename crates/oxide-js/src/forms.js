'use strict';

// What the user does with form controls that aren't text (files, sliders, colours, dates,
// list boxes), what the style system must know of controls, and popovers and commands.
// Evaluated before the prelude, which calls it with what it needs of its own.
globalThis.__oxide_forms = function (env) {
  const { O, H, HTMLElement, global, document, wrap, dispatch, trusted, inputType, validityOf, willValidate, listOf,
    doFocus, files, FileList, DOMException, Event, ToggleEvent, DragEvent, DataTransfer, mouseInit, pointerAt, accessor, setTimeout, dialogs } = env;
  const { isBlob, fileOf } = files;

  // As `oxide_html::checked::flag`.
  const FLAG = { INVALID: 1, INDETERMINATE: 2, UNCHOSEN: 4, TARGET: 8, POPOVER: 16, OUT_OF_RANGE: 32, TRIED: 64, CUSTOM: 128, CURRENT: 256 };
  const flag = (el, f) => O.flag(el.__oxideId, f);
  const setFlag = (el, f, on) => O.setFlag(el.__oxideId, f, !!on);
  const isDisabled = (el) => O.matches(el.__oxideId, ':disabled');
  const tell = (el, ...types) => { for (const type of types) dispatch(el, trusted(new Event(type, { bubbles: true, composed: type === 'input' }))); };
  // The user changed it for good.
  const changed = (el, ...types) => { setFlag(el, FLAG.TRIED, true); tell(el, ...types); };
  const isDate = (ty) => ['date', 'time', 'month', 'week', 'datetime-local'].includes(ty);
  const isPicked = (ty) => ty === 'file' || ty === 'color' || isDate(ty);

  // ---------------------------------------------------------------- files
  // A list of files keeps them out of the page's reach: writing to its indexes changes
  // nothing about what an input holds.
  const listed = new WeakMap(); // FileList -> its files
  const fileList = (all) => { const l = listOf(FileList, all); listed.set(l, Object.freeze([...all])); return l; };
  const chosen = new WeakMap(); // input -> FileList
  const filesOf = (input) => { let l = chosen.get(input); if (!l) chosen.set(input, (l = fileList([]))); return listed.get(l); };
  function putFiles(input, all) {
    chosen.set(input, fileList(all));
    const name = (f) => f.name.replace(/[\u0000-\u001f\u007f]/g, ' ');
    O.setValue(input.__oxideId, all.length > 1 ? `${all.length} files` : all.length ? name(all[0]) : '');
  }
  // As the browser hands them over: number, name, type, size, time of the last change.
  function fromBrowser(flat) {
    const out = [];
    for (let i = 0; i + 4 < flat.length; i += 5)
      out.push(fileOf(Number(flat[i + 3]) ? [{ file: flat[i], start: 0, len: Number(flat[i + 3]) }] : [], flat[i + 1], flat[i + 2], Number(flat[i + 4])));
    return out;
  }
  const same = (a, b) => a.length === b.length && a.every((f, i) => f.name === b[i].name && f.size === b[i].size && f.lastModified === b[i].lastModified);
  function takeFiles(input, all) {
    if (!input.hasAttribute('multiple')) all = all.slice(0, 1);
    if (same(filesOf(input), all)) { tell(input, 'cancel'); return; }
    putFiles(input, all);
    changed(input, 'input', 'change');
  }
  global.__oxide_files = (id, flat) => {
    const input = wrap(id);
    if (!input || inputType(input) !== 'file' || isDisabled(input)) return;
    if (flat === null) { dispatch(input, trusted(new Event('cancel', { bubbles: true }))); return; }
    takeFiles(input, fromBrowser(flat));
  };
  // Files dropped on the page from outside.
  global.__oxide_drop = (id, x, y, flat) => {
    const el = id === null ? document.documentElement : wrap(id);
    if (!el) return;
    pointerAt.x = x; pointerAt.y = y;
    const all = fromBrowser(flat), data = new DataTransfer();
    for (const f of all) data.items.add(f);
    const fire = (type, cancelable = true) => {
      data._mode = type === 'drop' ? 'readonly' : 'protected';
      data.effectAllowed = 'all';
      if (type !== 'drop') data.dropEffect = type === 'dragover' ? 'copy' : 'none';
      const ev = trusted(new DragEvent(type, mouseInit(el, { bubbles: true, cancelable, view: global, dataTransfer: data })));
      dispatch(el, ev);
      return ev.defaultPrevented;
    };
    const input = inputType(el) === 'file' && !isDisabled(el) ? el : null;
    fire('dragenter');
    const taken = fire('dragover') && data.dropEffect !== 'none';
    if (!taken && !input) { fire('dragleave', false); return; }
    if (!fire('drop') && input && input.isConnected) takeFiles(input, all);
    data._mode = 'protected';
  };
  Object.defineProperty(H.HTMLInputElement.prototype, 'files', accessor(
    function () { if (inputType(this) !== 'file') return null; filesOf(this); return chosen.get(this); },
    function (v) {
      if (inputType(this) !== 'file' || v === null) return;
      const all = listed.get(v);
      if (!all) throw new TypeError("Failed to set the 'files' property on 'HTMLInputElement': Failed to convert value to 'FileList'.");
      putFiles(this, [...all]);
    }));

  // ---------------------------------------------------------------- pickers
  // The browser shows them, and only right after the user did something here.
  const picking = new WeakMap(); // input -> the value before
  function openPicker(el) {
    picking.set(el, el.value);
    O.openPicker(el.__oxideId);
  }
  // A value from a picker; `done`: the last one.
  global.__oxide_picked = (id, value, done) => {
    const el = wrap(id), ty = el ? inputType(el) : '';
    if ((ty !== 'color' && !isDate(ty)) || isDisabled(el) || (isDate(ty) && el.hasAttribute('readonly'))) return;
    if (!picking.has(el)) picking.set(el, el.value);
    const was = el.value;
    if (value !== null) O.setValue(id, value);
    if (el.value !== was) changed(el, 'input');
    if (!done) return;
    const before = picking.get(el);
    picking.delete(el);
    O.valueKept(id); // no second `change` when it loses the focus
    if (el.value !== before) changed(el, 'change');
  };
  // The user chose one of their passwords for this field.
  global.__oxide_fill = (id, value) => {
    const el = wrap(id);
    if (!el || el.tagName !== 'INPUT' || !/^(text|search|url|tel|email|password)$/.test(el.type) || isDisabled(el) || el.hasAttribute('readonly') || el.value === value) return;
    O.setValue(id, value);
    changed(el, 'input');
    O.valueKept(id); // no second `change` when it loses the focus
    tell(el, 'change');
  };
  // What a click on a control does. Whether that was all.
  function activate(el, ev) {
    const ty = inputType(el);
    if (!isPicked(ty)) return false;
    if (isDisabled(el)) return true;
    if (!isDate(ty)) openPicker(el);
    // Its picture of a calendar or clock is at the end of the field.
    else if (ev.isTrusted && !el.hasAttribute('readonly') && ev.detail > 0) {
      const r = el.getBoundingClientRect();
      if (ev.clientX >= r.right - 24 && ev.clientX <= r.right) openPicker(el);
    }
    return true;
  }
  function showPicker() {
    if (isDisabled(this) || (this.hasAttribute('readonly') && isDate(inputType(this)))) throw new DOMException('The control is not mutable.', 'InvalidStateError');
    if (!O.recentlyUsed()) throw new DOMException('showPicker() requires a user gesture.', 'NotAllowedError');
    if (this.tagName === 'SELECT' ? !isList(this) : isPicked(inputType(this))) openPicker(this);
  }
  for (const C of [H.HTMLInputElement, H.HTMLSelectElement]) C.prototype.showPicker = showPicker;

  // ---------------------------------------------------------------- sliders
  let sliding = null; // { el, was }
  function slide(el) {
    const r = el.getBoundingClientRect(), m = O.metrics(el.__oxideId) || [0, 0, 0, 0], thumb = 16;
    const left = r.left + m[3], width = r.width - m[1] - m[3] - thumb;
    setSlider(el, O.sliderAt(el.__oxideId, width > 0 ? (pointerAt.x - left - thumb / 2) / width : 0));
  }
  function setSlider(el, value) {
    if (value === null || value === el.value) return false;
    O.setValue(el.__oxideId, value);
    tell(el, 'input');
    return true;
  }
  const SLIDER_KEYS = { ArrowRight: 1, ArrowUp: 1, ArrowLeft: -1, ArrowDown: -1, PageUp: 10, PageDown: -10, Home: -Infinity, End: Infinity };

  // ---------------------------------------------------------------- list boxes
  const isList = (s) => s.hasAttribute('multiple') || parseInt(s.getAttribute('size'), 10) > 1;
  const marks = new WeakMap(); // select -> { anchor, active }
  let choosing = null; // { sel, was, base, on }
  const optionsOf = (sel) => [...sel.querySelectorAll('option')];
  const stateOf = (opts) => opts.map((o) => O.isChecked(o.__oxideId));
  function setActive(sel, opts, i) {
    const old = marks.get(sel);
    if (old && old.option && old.option !== opts[i]) setFlag(old.option, FLAG.CURRENT, false);
    setFlag(opts[i], FLAG.CURRENT, true);
    marks.set(sel, { anchor: old ? old.anchor : i, active: i, option: opts[i] });
  }
  // Marks the options from the anchor to `i`; the others are as `base` has them.
  function choose(sel, opts, i, { anchor = i, base = null, on = true } = {}) {
    if (!sel.hasAttribute('multiple')) { anchor = i; base = null; on = true; }
    const [a, b] = anchor < i ? [anchor, i] : [i, anchor];
    setFlag(sel, FLAG.UNCHOSEN, false);
    opts.forEach((o, j) => {
      const want = j >= a && j <= b && !isDisabled(o) ? on : !!(base && base[j]);
      if (O.isChecked(o.__oxideId) !== want) O.setChecked(o.__oxideId, want);
    });
    setActive(sel, opts, i);
    marks.get(sel).anchor = anchor;
    const inner = opts[i].getBoundingClientRect(), outer = sel.getBoundingClientRect(), m = O.metrics(sel.__oxideId) || [0, 0, 0, 0];
    const over = inner.top - outer.top - m[0], under = inner.bottom - outer.bottom + m[2];
    if (inner.height && (over < 0 || under > 0)) sel.scrollTop += over < 0 ? over : under;
  }
  function pressOption(sel, option) {
    const opts = optionsOf(sel), i = opts.indexOf(option), was = stateOf(opts);
    choosing = { sel, was, base: null, on: true };
    if (i < 0 || isDisabled(option)) return;
    const { ctrlKey, metaKey, shiftKey } = mouseInit(sel, {});
    const mark = marks.get(sel);
    if (shiftKey && mark) choosing.base = ctrlKey ? was : null;
    else if (ctrlKey || metaKey) { choosing.base = was; choosing.on = !was[i]; }
    choose(sel, opts, i, { anchor: shiftKey && mark ? Math.min(mark.anchor, opts.length - 1) : i, base: choosing.base, on: choosing.on });
  }
  function dragOver(under) {
    const { sel, base, on } = choosing, opts = optionsOf(sel), mark = marks.get(sel);
    if (!sel.isConnected || !mark || !opts.length) return;
    let option = under && under.closest ? under.closest('option') : null;
    if (!option || !sel.contains(option)) {
      const r = sel.getBoundingClientRect(), by = pointerAt.y < r.top ? -1 : pointerAt.y >= r.bottom ? 1 : 0;
      option = by ? opts[mark.active + by] : null;
    }
    const i = opts.indexOf(option);
    if (i >= 0 && i !== mark.active) choose(sel, opts, i, { anchor: Math.min(mark.anchor, opts.length - 1), base, on });
  }
  function settle(sel, was) {
    if (stateOf(optionsOf(sel)).some((on, i) => on !== was[i])) changed(sel, 'input', 'change');
  }
  function listKey(sel, key, { ctrlKey, shiftKey, altKey, metaKey }) {
    const opts = optionsOf(sel);
    if (!opts.length || altKey || metaKey) return false;
    const many = sel.hasAttribute('multiple'), was = stateOf(opts), mark = marks.get(sel);
    const at = mark && mark.active < opts.length ? mark.active : Math.max(was.lastIndexOf(true), 0);
    const step = (from, dir) => { for (let i = from; i >= 0 && i < opts.length; i += dir) if (!isDisabled(opts[i])) return i; return -1; };
    const page = Math.max(1, (parseInt(sel.getAttribute('size'), 10) || 4) - 1);
    const started = was.includes(true) || (mark && mark.active < opts.length);
    let to = -1;
    if (key === 'ArrowDown') to = step(started ? at + 1 : 0, 1);
    else if (key === 'ArrowUp') to = step(started ? at - 1 : opts.length - 1, -1);
    else if (key === 'PageDown') to = step(Math.min(at + page, opts.length - 1), -1);
    else if (key === 'PageUp') to = step(Math.max(at - page, 0), 1);
    else if (key === 'Home') to = step(0, 1);
    else if (key === 'End') to = step(opts.length - 1, -1);
    else if (key === ' ') {
      if (many && ctrlKey) { const base = was.slice(); choose(sel, opts, at, { base, on: !was[at] }); } else choose(sel, opts, at);
      settle(sel, was);
      return true;
    } else if (key.toLowerCase() === 'a' && ctrlKey && many) {
      opts.forEach((o) => { if (!isDisabled(o)) O.setChecked(o.__oxideId, true); });
      settle(sel, was);
      return true;
    } else if (key.length === 1 && !ctrlKey) {
      const starts = (o) => o.textContent.trim().toLowerCase().startsWith(key.toLowerCase());
      for (let n = 1; n <= opts.length && to < 0; n++) { const i = (at + n) % opts.length; if (starts(opts[i]) && !isDisabled(opts[i])) to = i; }
    } else return false;
    if (to < 0) return true;
    // With Ctrl, only the place moves; the space bar then chooses.
    if (many && ctrlKey && !shiftKey) { setActive(sel, opts, to); marks.get(sel).anchor = to; opts[to].scrollIntoView({ block: 'nearest' }); return true; }
    choose(sel, opts, to, { anchor: shiftKey && many ? Math.min(mark ? mark.anchor : at, opts.length - 1) : to });
    settle(sel, was);
    return true;
  }

  // ---------------------------------------------------------------- the pointer and keys
  // A press that nobody cancelled; whether it selects no text.
  function press(under) {
    sliding = choosing = null;
    if (inputType(under) === 'range' && !isDisabled(under)) {
      sliding = { el: under, was: under.value };
      slide(under);
      return true;
    }
    const sel = under.closest ? under.closest('select') : null;
    if (!sel || !isList(sel) || isDisabled(sel)) return false;
    pressOption(sel, under.closest('option'));
    return true;
  }
  function move(under) {
    if (sliding) { if (sliding.el.isConnected && !isDisabled(sliding.el)) slide(sliding.el); } else if (choosing) dragOver(under);
  }
  function release() {
    const s = sliding, c = choosing;
    sliding = choosing = null;
    if (s && s.el.value !== s.was) changed(s.el, 'change');
    if (c) settle(c.sel, c.was);
  }
  // Whether a key was for the control.
  function key(el, name, mods) {
    const ty = inputType(el);
    if (el.tagName === 'SELECT') return isList(el) && !isDisabled(el) && listKey(el, name, mods);
    if (!ty || isDisabled(el)) return false;
    if (ty === 'range') {
      const by = SLIDER_KEYS[name];
      if (by === undefined || mods.ctrlKey || mods.altKey || mods.metaKey) return false;
      if (setSlider(el, O.sliderBy(el.__oxideId, by))) changed(el, 'change');
      return true;
    }
    if ((ty === 'file' || ty === 'color') && (name === 'Enter' || name === ' ')) { el.click(); return true; }
    if (isDate(ty) && !el.hasAttribute('readonly') && (name === 'F4' || (mods.altKey && (name === 'ArrowDown' || name === 'ArrowUp')))) { openPicker(el); return true; }
    return false;
  }

  // ---------------------------------------------------------------- what styles go by
  const formOf = (el) => el.form || null;
  // Looks at the controls whose value may not do, and says so to the style system.
  global.__oxide_refreshForms = () => {
    if (open.length) tidy();
    const ids = O.staleForms();
    if (!ids) return;
    const bad = new Set(), groups = new Map(), before = [], radios = [];
    const judged = (el, no) => {
      setFlag(el, FLAG.INVALID, no);
      if (!no) return;
      if (formOf(el)) bad.add(formOf(el));
      for (let e = el.parentElement; e; e = e.parentElement) if (e.tagName === 'FIELDSET') bad.add(e);
    };
    for (const id of ids) {
      const el = wrap(id);
      if (el.tagName === 'FORM' || el.tagName === 'FIELDSET') { before.push(el); continue; }
      const ty = inputType(el);
      if (ty === 'radio') { radios.push(el); continue; }
      const valid = willValidate(el) ? validityOf(el) : null;
      judged(el, !!valid && !valid.valid);
      setFlag(el, FLAG.OUT_OF_RANGE, !!valid && (valid.rangeUnderflow || valid.rangeOverflow));
    }
    // Radio buttons by their groups: one that must be chosen from is wrong as a whole.
    for (const el of radios) {
      const root = formOf(el) || el.getRootNode(), name = el.getAttribute('name') || el;
      if (!groups.has(root)) groups.set(root, new Map());
      const of = groups.get(root);
      if (!of.has(name)) of.set(name, []);
      of.get(name).push(el);
    }
    for (const of of groups.values()) for (const g of of.values()) {
      const none = !g.some((r) => O.isChecked(r.__oxideId)), missing = none && g.some((r) => r.hasAttribute('required'));
      for (const r of g) {
        setFlag(r, FLAG.INDETERMINATE, none);
        judged(r, willValidate(r) && (missing || flag(r, FLAG.CUSTOM)));
      }
    }
    for (const h of before) if (!bad.has(h)) setFlag(h, FLAG.INVALID, false);
    for (const h of bad) setFlag(h, FLAG.INVALID, true);
    O.formsJudged();
  };
  Object.defineProperty(H.HTMLInputElement.prototype, 'indeterminate', accessor(
    function () { return inputType(this) !== 'radio' && flag(this, FLAG.INDETERMINATE); },
    function (v) { if (inputType(this) !== 'radio') setFlag(this, FLAG.INDETERMINATE, v); }));
  let target = null;
  function setTarget(el) {
    if (target === el) return;
    if (target) setFlag(target, FLAG.TARGET, false);
    target = el || null;
    if (target) setFlag(target, FLAG.TARGET, true);
  }

  // ---------------------------------------------------------------- popovers
  // The open ones, the last in front.
  let open = [];
  const openers = new WeakMap(), focusBefore = new WeakMap();
  const kindOf = (el) => {
    const v = el.getAttribute('popover');
    if (v === null) return null;
    const k = v.toLowerCase();
    return k === '' || k === 'auto' ? 'auto' : k === 'hint' ? 'hint' : 'manual';
  };
  const isOpen = (el) => flag(el, FLAG.POPOVER);
  const toggled = (el, type, oldState, newState, cancelable, source) => {
    const ev = trusted(new ToggleEvent(type, { oldState, newState, cancelable }));
    Object.defineProperty(ev, 'source', { value: source || null, configurable: true });
    return dispatch(el, ev);
  };
  const later = new WeakMap(); // el -> what a `toggle` on its way says it was
  function tellLater(el, oldState, newState, source) {
    const waits = later.get(el);
    const from = waits ? waits.from : oldState;
    if (waits) clearTimeout(waits.timer);
    later.set(el, { from, timer: setTimeout(() => { later.delete(el); toggled(el, 'toggle', from, newState, false, source); }, 0) });
  }
  // The popover `el` is in, or that was opened from it.
  function popoverAround(el) {
    for (let e = el; e; e = e.parentElement || (e.getRootNode && e.getRootNode().host) || null) {
      if (open.includes(e) && kindOf(e) !== 'manual') return e;
      const t = invoked(e);
      if (t && open.includes(t) && kindOf(t) !== 'manual') return t;
    }
    return null;
  }
  const invoked = (e) => (e.tagName === 'BUTTON' || e.tagName === 'INPUT' ? popoverTarget(e) || commandTarget(e) : null);
  // Closes those that close by themselves, down to `keep` (or all of them).
  function hideDownTo(keep, focus) {
    for (const p of [...open].reverse()) {
      if (p === keep) break;
      if (kindOf(p) !== 'manual') hide(p, focus, true);
    }
  }
  function show(el, source, mayThrow = true) {
    const fail = (name, text) => { if (mayThrow) throw new DOMException(text, name); };
    const kind = kindOf(el);
    if (kind === null) { fail('NotSupportedError', 'Not supported on elements that do not have a valid value for the popover attribute.'); return; }
    if (isOpen(el)) return;
    if (!el.isConnected || (el.tagName === 'DIALOG' && el.hasAttribute('open'))) { fail('InvalidStateError', 'Invalid on disconnected popover elements or already open dialogs.'); return; }
    if (!toggled(el, 'beforetoggle', 'closed', 'open', true, source) || !el.isConnected || isOpen(el) || kindOf(el) !== kind) return;
    if (source) openers.set(el, source); else openers.delete(el);
    if (kind !== 'manual') hideDownTo(popoverAround(el.parentElement) || (source && popoverAround(source)) || null, false);
    if (!el.isConnected || isOpen(el)) return;
    const focused = document.activeElement;
    setFlag(el, FLAG.POPOVER, true);
    open.push(el);
    dialogs.raise(el);
    const wants = el.hasAttribute('autofocus') ? el : el.querySelector('[autofocus]');
    if (wants) { focusBefore.set(el, focused); doFocus(wants, false); } else if (kind !== 'manual') focusBefore.set(el, focused);
    tellLater(el, 'closed', 'open', source);
  }
  function hide(el, focus = true, events = true) {
    if (!isOpen(el)) return;
    if (kindOf(el) !== 'manual' && open.includes(el)) hideDownTo(el, focus);
    if (events) { toggled(el, 'beforetoggle', 'open', 'closed', false, null); if (!isOpen(el)) return; }
    setFlag(el, FLAG.POPOVER, false);
    open = open.filter((p) => p !== el);
    dialogs.lower(el);
    const back = focusBefore.get(el);
    focusBefore.delete(el);
    if (focus && back && back.isConnected && back !== document.body && el.contains(document.activeElement)) doFocus(back, false);
    if (events) tellLater(el, 'open', 'closed', null);
  }
  function toggle(el, force, source) {
    if (typeof force === 'object' && force) { source = force.source; force = force.force; }
    if (isOpen(el) && force !== true) hide(el); else if (!isOpen(el) && force !== false) show(el, source);
    return isOpen(el);
  }
  Object.assign(HTMLElement.prototype, {
    showPopover(o) { show(this, o && o.source); },
    hidePopover() {
      if (kindOf(this) === null) throw new DOMException('Not supported on elements that do not have a valid value for the popover attribute.', 'NotSupportedError');
      hide(this);
    },
    togglePopover(force) {
      if (kindOf(this) === null) throw new DOMException('Not supported on elements that do not have a valid value for the popover attribute.', 'NotSupportedError');
      return toggle(this, force);
    },
  });
  Object.defineProperty(HTMLElement.prototype, 'popover', accessor(function () { return kindOf(this); }, function (v) {
    if (v === null || v === undefined) this.removeAttribute('popover'); else this.setAttribute('popover', String(v));
  }));
  // Popovers whose element is gone, or isn't one any more, are closed.
  let tidying = false; // (What hears of it may ask for styles, which comes back here.)
  function tidy() {
    if (tidying) return;
    tidying = true;
    try { for (const p of [...open]) if (!p.isConnected || kindOf(p) === null) hide(p, false, p.isConnected); } finally { tidying = false; }
  }
  // A press beside popovers closes them, on release at the same place.
  let pressedIn;
  function pressPopovers(under) { if (open.length) { tidy(); pressedIn = popoverAround(under); } }
  function releasePopovers(under) {
    if (!open.length || pressedIn === undefined) return;
    const at = popoverAround(under), was = pressedIn;
    pressedIn = undefined;
    if (at === was) hideDownTo(at, false);
  }
  // Escape: whether there was one to close. A modal dialog in front of it goes first.
  function closeByKey() {
    tidy();
    const p = open.filter((x) => kindOf(x) !== 'manual').pop();
    if (!p || !dialogs.isInFront(p)) return false;
    hide(p);
    return true;
  }

  // ---------------------------------------------------------------- commands
  const byId = (el, attr) => { const id = el.getAttribute(attr), root = id && el.getRootNode(); return (root && root.getElementById && root.getElementById(id)) || null; };
  const given = new WeakMap(); // button -> { attribute: element a script set }
  const related = (el, attr) => { const own = (given.get(el) || {})[attr]; return own && own.isConnected && el.getAttribute(attr) === '' ? own : byId(el, attr); };
  const popoverTarget = (b) => { const t = related(b, 'popovertarget'); return t && kindOf(t) !== null ? t : null; };
  const commandTarget = (b) => related(b, 'commandfor');
  function relate(proto, name, attr) {
    Object.defineProperty(proto, name, accessor(function () { return related(this, attr); }, function (v) {
      if (v === null || v === undefined) { given.delete(this); this.removeAttribute(attr); return; }
      this.setAttribute(attr, '');
      given.set(this, { ...given.get(this), [attr]: v });
    }));
  }
  const COMMANDS = ['toggle-popover', 'show-popover', 'hide-popover', 'show-modal', 'close', 'request-close'];
  for (const C of [H.HTMLButtonElement, H.HTMLInputElement]) {
    relate(C.prototype, 'popoverTargetElement', 'popovertarget');
    Object.defineProperty(C.prototype, 'popoverTargetAction', accessor(
      function () { const v = (this.getAttribute('popovertargetaction') || '').toLowerCase(); return ['show', 'hide'].includes(v) ? v : 'toggle'; },
      function (v) { this.setAttribute('popovertargetaction', String(v)); }));
  }
  relate(H.HTMLButtonElement.prototype, 'commandForElement', 'commandfor');
  const commandOf = (b) => { const c = b.getAttribute('command') || ''; return c.startsWith('--') ? c : COMMANDS.includes(c.toLowerCase()) ? c.toLowerCase() : ''; };
  Object.defineProperty(H.HTMLButtonElement.prototype, 'command', accessor(function () { return commandOf(this); }, function (v) { this.setAttribute('command', String(v)); }));
  class CommandEvent extends Event {
    constructor(type, init = {}) { super(type, init); this.command = String(init.command ?? ''); this.source = init.source ?? null; }
  }
  // What a button does to another element. Whether it did.
  function command(button) {
    const at = button.tagName === 'BUTTON' ? commandTarget(button) : null;
    if (at) {
      const c = commandOf(button);
      const own = c.startsWith('--');
      const works = own || (c.endsWith('popover') ? kindOf(at) !== null : at.tagName === 'DIALOG');
      if (!c || !works || !dispatch(at, trusted(new CommandEvent('command', { command: c, source: button, cancelable: true, composed: true }))) || own) return true;
      if (c === 'show-popover') show(at, button, false);
      else if (c === 'hide-popover') hide(at);
      else if (c === 'toggle-popover') { if (isOpen(at)) hide(at); else show(at, button, false); }
      else if (c === 'show-modal') { if (!at.hasAttribute('open')) dialogs.open(at); }
      else if (c === 'close') dialogs.close(at, button.getAttribute('value') ?? undefined);
      else dialogs.ask(at, button.getAttribute('value') ?? undefined);
      return true;
    }
    const t = popoverTarget(button);
    if (!t) return false;
    const how = button.popoverTargetAction;
    if (isOpen(t) ? how !== 'show' : how !== 'hide') { if (isOpen(t)) hide(t); else show(t, button, false); }
    return true;
  }

  Object.assign(global, { CommandEvent });
  return { FLAG, flag, setFlag, isDisabled, isList, filesOf, putFiles, fileList, changed, activate, press, move, release, key, setTarget, setCustom: (el, on) => setFlag(el, FLAG.CUSTOM, on),
    tidy, pressPopovers, releasePopovers, closeByKey, command, open: () => open };
};
