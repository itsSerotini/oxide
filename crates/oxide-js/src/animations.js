'use strict';

// The Web Animations API: `element.animate()`, `Animation`, `KeyframeEffect`. Evaluated
// before the prelude, which calls it.
//
// Scripts' animations are described to the browser (`O.effect`), which shows them; here is
// what scripts see of them: times, states, promises and events. CSS transitions and
// animations aren't listed by `getAnimations()`.
globalThis.__oxide_animations = function (env) {
  const { O, document, DOMException, EventTarget, Event, Element, dispatch, trusted, eventHandler, setTimer, clearTimer, idOf } = env;
  const later = (f) => { Promise.resolve().then(f); };
  const own = (o, C) => { if (!(o instanceof C)) throw new TypeError('Illegal invocation'); return o; };

  // The time stands still while a script runs.
  let now = null;
  const time = () => {
    if (now === null) { now = O.now(); later(() => { now = null; }); }
    return now;
  };
  class AnimationTimeline { get currentTime() { return time(); } }
  class DocumentTimeline extends AnimationTimeline {
    constructor(options) { super(); this._origin = Number((options && options.originTime) || 0); }
    get currentTime() { return time() - this._origin; }
  }
  const timeline = new DocumentTimeline();

  // ---------------------------------------------------------------- effects
  const DIRECTIONS = ['normal', 'reverse', 'alternate', 'alternate-reverse'], FILLS = ['none', 'forwards', 'backwards', 'both'];
  const DEFAULTS = { delay: 0, endDelay: 0, fill: 'auto', iterationStart: 0, iterations: 1, duration: 'auto', direction: 'normal', easing: 'linear' };
  const easing = (text) => {
    const e = O.easing(String(text));
    if (e === null) throw new TypeError(`'${text}' is not a valid value for easing`);
    return e;
  };
  function timingOf(options, was) {
    const t = { ...was };
    if (options == null) return t;
    if (typeof options !== 'object') options = { duration: Number(options) };
    const wrong = (k) => { throw new TypeError(`Invalid value for ${k}`); };
    for (const k of ['delay', 'endDelay']) if (options[k] !== undefined && !Number.isFinite((t[k] = Number(options[k])))) wrong(k);
    if (options.iterationStart !== undefined && !((t.iterationStart = Number(options.iterationStart)) >= 0 && t.iterationStart < Infinity)) wrong('iterationStart');
    if (options.iterations !== undefined && !((t.iterations = Number(options.iterations)) >= 0)) wrong('iterations');
    if (options.duration !== undefined) {
      t.duration = options.duration === 'auto' ? 'auto' : Number(options.duration);
      if (t.duration !== 'auto' && !(t.duration >= 0)) wrong('duration');
    }
    if (options.direction !== undefined && !DIRECTIONS.includes((t.direction = String(options.direction)))) wrong('direction');
    if (options.fill !== undefined && !['auto', ...FILLS].includes((t.fill = String(options.fill)))) wrong('fill');
    if (options.easing !== undefined) t.easing = easing(options.easing);
    return t;
  }

  const SPECIAL = new Set(['offset', 'easing', 'composite', 'computedOffset']);
  const cssName = (k) => (k === 'cssFloat' ? 'float' : k === 'cssOffset' ? 'offset' : k.startsWith('--') ? k : k.replace(/[A-Z]/g, (c) => '-' + c.toLowerCase()));
  function framesOf(input) {
    if (input == null) return [];
    if (typeof input !== 'object') throw new TypeError('Keyframes must be an object or a list');
    const list = [];
    if (typeof input[Symbol.iterator] === 'function') {
      for (const f of input) {
        if (f != null && typeof f !== 'object') throw new TypeError('Keyframes must be objects');
        const out = { offset: null, easing: 'linear', composite: 'auto' };
        for (const k in f || {}) {
          if (k === 'offset') out.offset = f.offset == null ? null : Number(f.offset);
          else if (k === 'easing') out.easing = easing(f.easing);
          else if (k === 'composite') out.composite = String(f.composite);
          else if (!SPECIAL.has(k)) out[k] = String(f[k]);
        }
        list.push(out);
      }
    } else {
      // `{ opacity: [0, 1], offset: […], easing: … }`: each property spread evenly.
      const at = new Map();
      const all = (v) => (v == null ? [] : typeof v === 'object' && typeof v[Symbol.iterator] === 'function' ? [...v] : [v]);
      for (const k in input) {
        if (SPECIAL.has(k)) continue;
        const values = all(input[k]);
        values.forEach((v, i) => {
          const o = values.length < 2 ? 1 : i / (values.length - 1);
          if (!at.has(o)) at.set(o, { offset: null, computedOffset: o, easing: 'linear', composite: 'auto' });
          at.get(o)[k] = String(v);
        });
      }
      list.push(...[...at.values()].sort((a, b) => a.computedOffset - b.computedOffset));
      const offsets = all(input.offset), easings = all(input.easing).map(easing), composites = all(input.composite).map(String);
      list.forEach((f, i) => {
        if (i < offsets.length && offsets[i] != null) f.offset = Number(offsets[i]);
        if (easings.length) f.easing = easings[i % easings.length];
        if (composites.length) f.composite = composites[i % composites.length];
      });
    }
    let last = 0;
    for (const f of list) {
      if (f.offset === null) continue;
      if (!(f.offset >= last && f.offset <= 1)) throw new TypeError('Offsets must be in order, from 0 to 1');
      last = f.offset;
    }
    // Those without an offset are spread between their neighbours.
    const offsets = list.map((f) => f.offset);
    if (offsets.length) offsets[offsets.length - 1] ??= 1;
    if (offsets.length > 1) offsets[0] ??= 0;
    for (let i = 1, from = 0; i < offsets.length; i++) {
      if (offsets[i] === null) continue;
      for (let k = from + 1; k < i; k++) offsets[k] = offsets[from] + ((offsets[i] - offsets[from]) * (k - from)) / (i - from);
      from = i;
    }
    list.forEach((f, i) => { f.computedOffset = offsets[i]; });
    return list;
  }

  class AnimationEffect {
    getTiming() { return { ...this._timing }; }
    getComputedTiming() {
      const t = this._timing, duration = this._duration(), activeDuration = this._active();
      const local = this._animation ? this._animation.currentTime : null;
      const p = this._progress(local);
      return {
        ...t, duration, fill: t.fill === 'auto' ? 'none' : t.fill, activeDuration, endTime: this._end(), localTime: local,
        progress: p && p[0], currentIteration: p && p[1],
      };
    }
    updateTiming(options) { this._timing = timingOf(options, this._timing); if (this._animation) this._animation._changed(); }
    _duration() { return this._timing.duration === 'auto' ? 0 : this._timing.duration; }
    _active() { return this._duration() && this._timing.iterations ? this._duration() * this._timing.iterations : 0; }
    _end() { return Math.max(0, this._timing.delay + this._active() + this._timing.endDelay); }
    // Progress and iteration at a time (without the easing), or null.
    _progress(local) {
      if (local === null) return null;
      const t = this._timing, duration = this._duration(), active = this._active();
      const before = local < t.delay || (local === t.delay && this._animation && this._animation.playbackRate < 0);
      const after = !before && local >= t.delay + active;
      if ((before && !['backwards', 'both'].includes(t.fill)) || (after && !['forwards', 'both'].includes(t.fill))) return null;
      const at = Math.min(Math.max(local - t.delay, 0), active);
      let overall = (duration ? at / duration : before ? 0 : t.iterations) + t.iterationStart;
      if (overall === Infinity) overall = t.iterationStart;
      let part = overall % 1;
      if (part === 0 && after && t.iterations !== 0 && overall > 0) part = 1;
      const iteration = after && t.iterations === Infinity ? Infinity : part === 1 ? Math.floor(overall) - 1 : Math.floor(overall);
      const odd = iteration % 2 === 1;
      const back = t.direction === 'reverse' || (t.direction === 'alternate' && odd) || (t.direction === 'alternate-reverse' && !odd);
      return [back ? 1 - part : part, iteration];
    }
  }
  class KeyframeEffect extends AnimationEffect {
    constructor(target, keyframes, options) {
      super();
      if (target instanceof KeyframeEffect && keyframes === undefined) {
        const o = target;
        Object.assign(this, { _target: o._target, _pseudo: o._pseudo, _frames: o._frames.map((f) => ({ ...f })), _timing: { ...o._timing }, _animation: null, composite: o.composite });
        return;
      }
      if (target !== null && !(target instanceof Element)) throw new TypeError("Failed to construct 'KeyframeEffect': the target is not an Element");
      this._animation = null;
      this._target = target;
      this._pseudo = null;
      this.composite = (options && options.composite) || 'replace';
      this._timing = timingOf(options, DEFAULTS);
      this._frames = framesOf(keyframes);
      if (options && options.pseudoElement != null) this.pseudoElement = options.pseudoElement;
    }
    get target() { return this._target; }
    set target(t) { this._target = t; this._told(); }
    get pseudoElement() { return this._pseudo; }
    set pseudoElement(p) {
      if (p != null && !/^::?[a-z-]+$/i.test(p)) throw new DOMException(`'${p}' is not a valid pseudo-element`, 'SyntaxError');
      this._pseudo = p == null ? null : String(p).replace(/^:(?!:)/, '::');
      this._told();
    }
    getKeyframes() { return this._frames.map((f) => ({ ...f })); }
    setKeyframes(k) { this._frames = framesOf(k); this._told(); }
    _told() { if (this._animation) changed(); }
    _properties() { return new Set(this._frames.flatMap((f) => Object.keys(f).filter((k) => !SPECIAL.has(k)))); }
  }

  // ---------------------------------------------------------------- animations
  // Those that show, or will: the browser hears of these.
  const active = new Map();
  let last = 0, stale = false;
  function changed() { if (!stale) { stale = true; later(tell); } }
  function tell() {
    if (!stale) return;
    stale = false;
    for (const [id, a] of active) {
      const e = a._effect;
      if (!(e instanceof KeyframeEffect) || !e._target || !a._shows()) { active.delete(id); continue; }
      const which = e._pseudo && e._pseudo.slice(2).toLowerCase();
      if (which && which !== 'before' && which !== 'after') continue;
      const node = idOf(e._target);
      if (node === null) continue;
      const t = e._timing, css = [];
      for (const f of e._frames) css.push(Object.keys(f).filter((k) => !SPECIAL.has(k)).map((k) => `${cssName(k)}:${f[k]}`).join(';'), f.easing);
      const n = [t.delay, e._duration(), t.iterations, t.iterationStart, DIRECTIONS.indexOf(t.direction), Math.max(0, FILLS.indexOf(t.fill)),
        a.currentTime ?? 0, a.playState === 'running' ? 0 : 1, a._rate];
      O.effect(id, node, which || '', t.easing, n, e._frames.map((f) => f.computedOffset), css);
    }
    O.effects();
  }

  function promise() {
    const p = {};
    p.promise = new Promise((yes, no) => { p.resolve = yes; p.reject = no; });
    p.promise.catch(() => {});
    return p;
  }
  class AnimationPlaybackEvent extends Event {
    constructor(type, init = {}) { super(type, init); this.currentTime = init.currentTime ?? null; this.timelineTime = init.timelineTime ?? null; }
  }

  class Animation extends EventTarget {
    constructor(effect = null, line) {
      super();
      this.id = '';
      this.timeline = line === undefined ? timeline : line;
      this.replaceState = 'active';
      this._no = ++last;
      this._rate = 1;
      this._start = this._hold = null;
      this._pending = null;
      this._ready = promise();
      this._ready.resolve(this);
      this._finished = promise();
      this._done = false;
      this._timer = 0;
      this._effect = null;
      this.effect = effect;
    }
    get effect() { return this._effect; }
    set effect(e) {
      if (e && e._animation && e._animation !== this) e._animation.effect = null;
      if (this._effect) this._effect._animation = null;
      this._effect = e;
      if (e) e._animation = this;
      this._changed();
    }
    get ready() { return this._ready.promise; }
    get finished() { return this._finished.promise; }
    get pending() { return this._pending !== null; }
    get startTime() { return this._start; }
    set startTime(v) {
      const at = this.currentTime;
      this._settle();
      this._start = v == null ? null : Number(v);
      this._hold = this._start === null ? at : null;
      this._changed(true);
    }
    get currentTime() {
      if (this._hold !== null) return this._hold;
      return this._start === null || !this.timeline ? null : (this.timeline.currentTime - this._start) * this._rate;
    }
    set currentTime(v) {
      if (v == null) { if (this.currentTime !== null) throw new TypeError('currentTime may not be changed to unresolved'); return; }
      this._seek(Number(v));
      if (this._pending === 'pause') { this._start = null; this._hold = Number(v); this._settle(); }
      this._changed(true);
    }
    _seek(v) {
      if (this._hold !== null || this._start === null || !this.timeline || this._rate === 0) this._hold = v;
      else this._start = this.timeline.currentTime - v / this._rate;
      if (!this.timeline) this._start = null;
    }
    get playbackRate() { return this._rate; }
    set playbackRate(v) { const at = this.currentTime; this._rate = Number(v); if (at !== null) this._seek(at); this._changed(true); }
    updatePlaybackRate(v) { this.playbackRate = v; if (this.playState === 'running') this.play(); }
    get playState() {
      const at = this.currentTime;
      if (at === null && this._pending === null) return 'idle';
      if (this._pending === 'pause' || (this._start === null && this._pending !== 'play')) return 'paused';
      if (at !== null && this._pending !== 'play' && ((this._rate > 0 && at >= this._limit()) || (this._rate < 0 && at <= 0))) return 'finished';
      return 'running';
    }
    _limit() { return this._effect ? this._effect._end() : 0; }
    play() { this._play(true); }
    _play(rewind) {
      const at = this.currentTime, end = this._limit();
      if (this._rate >= 0 && rewind && (at === null || at < 0 || at >= end)) this._hold = 0;
      else if (this._rate < 0 && rewind && (at === null || at <= 0 || at > end)) {
        if (end === Infinity) throw new DOMException("Can't play backwards from an infinite end", 'InvalidStateError');
        this._hold = end;
      } else if (at === null) this._hold = 0;
      else if (this._start !== null && this._pending === null && !rewind) return;
      else if (this._start === null || this._pending !== null) this._hold = at;
      this._wait('play');
    }
    pause() {
      if (this.playState === 'paused') return;
      const at = this.currentTime;
      if (at === null) this._hold = this._rate >= 0 ? 0 : this._limit();
      if (this._hold === Infinity) throw new DOMException("Can't pause at an infinite end", 'InvalidStateError');
      this._wait('pause');
    }
    // Starts or pauses once this task is over.
    _wait(what) {
      if (this._pending === null) this._ready = promise();
      this._pending = what;
      const ready = this._ready;
      const at = () => { if (this._pending === what && this._ready === ready) this._begin(); };
      setTimer(at, 0);
      this._changed();
    }
    _begin() {
      const t = this.timeline ? this.timeline.currentTime : null;
      if (t === null) return;
      if (this._pending === 'play') {
        if (this._hold !== null) { this._start = this._rate === 0 ? t : t - this._hold / this._rate; if (this._rate !== 0) this._hold = null; }
      } else {
        if (this._start !== null && this._hold === null) this._hold = (t - this._start) * this._rate;
        this._start = null;
      }
      this._settle();
      this._changed();
    }
    _settle() { if (this._pending !== null) { this._pending = null; this._ready.resolve(this); } }
    reverse() {
      const was = this._rate;
      this.playbackRate = -was;
      try { this._play(true); } catch (e) { this.playbackRate = was; throw e; }
    }
    finish() {
      const end = this._limit();
      if (this._rate === 0 || (this._rate > 0 && end === Infinity)) throw new DOMException("Can't finish an animation without an end", 'InvalidStateError');
      const at = this._rate > 0 ? end : 0;
      this._hold = null;
      this._start = (this.timeline ? this.timeline.currentTime : 0) - at / this._rate;
      this._settle();
      this._changed(true, true);
    }
    cancel() {
      if (this.playState !== 'idle') {
        const gone = () => new DOMException('The user aborted a request.', 'AbortError');
        if (this._pending !== null) { this._pending = null; this._ready.reject(gone()); this._ready = promise(); this._ready.resolve(this); }
        this._finished.reject(gone());
        this._finished = promise();
        this._done = false;
        this._send('cancel', null);
      }
      this._start = this._hold = null;
      this._changed();
    }
    persist() { this.replaceState = 'persisted'; }
    commitStyles() {
      const e = this._effect, el = e && e._target;
      if (!el || !el.style) throw new DOMException('Nothing to write the styles to', 'NoModificationAllowedError');
      const now = getComputedStyle(el);
      for (const [k, v] of [...e._properties()].map((k) => [cssName(k), now.getPropertyValue(cssName(k))])) el.style.setProperty(k, v);
    }
    _send(type, at) {
      const ev = trusted(new AnimationPlaybackEvent(type, { currentTime: at, timelineTime: time() }));
      setTimer(() => dispatch(this, ev), 0);
    }
    // Whether it has a part in how the page looks, now or later.
    _shows() {
      const s = this.playState;
      if (s === 'idle' || this.replaceState === 'removed' || !this._effect) return false;
      return s !== 'finished' || this._effect._progress(this.currentTime) !== null;
    }
    // Its times, state or effect changed.
    _changed(seeked = false, now = false) {
      clearTimer(this._timer);
      const e = this._effect;
      const over = this.playState === 'finished';
      if (over) {
        // It stays where it ended.
        const at = this.currentTime, end = this._rate > 0 ? this._limit() : 0;
        if (this._hold === null) this._hold = seeked && !now ? (this._rate > 0 ? Math.max(at, end) : Math.min(at, end)) : end;
        if (!this._done) {
          this._done = true;
          const is = this._finished;
          const tell = () => {
            if (!this._done || this._finished !== is) return;
            is.resolve(this);
            this._send('finish', this.currentTime);
          };
          if (now) tell(); else later(tell);
          this._replace();
        }
      } else {
        if (this._done) { this._done = false; this._finished = promise(); }
        if (this._start !== null && this._pending === null && this._rate !== 0) {
          this._hold = null;
          const at = this.currentTime, left = this._rate > 0 ? (this._limit() - at) / this._rate : at / -this._rate;
          // (Never early: the end is looked at again.)
          if (left < 2 ** 31) this._timer = setTimer(() => this._changed(), Math.max(0, Math.ceil(left)));
        }
      }
      if (e instanceof KeyframeEffect && e._target && this._shows()) { active.set(this._no, this); changed(); } else if (active.delete(this._no)) changed();
    }
    // What it covers for good needs no older animation that is over.
    _replace() {
      const e = this._effect;
      if (!(e instanceof KeyframeEffect) || !this._shows()) return;
      const mine = e._properties();
      for (const a of active.values()) {
        const o = a._effect;
        if (a._no >= this._no || !a._done || a.replaceState !== 'active' || o._target !== e._target || o._pseudo !== e._pseudo) continue;
        if (![...o._properties()].every((p) => mine.has(p))) continue;
        a.replaceState = 'removed';
        active.delete(a._no);
        a._send('remove', a.currentTime);
      }
    }
  }
  for (const type of ['finish', 'cancel', 'remove']) eventHandler(Animation.prototype, type);
  for (const C of [Animation, KeyframeEffect, AnimationEffect, AnimationTimeline, DocumentTimeline]) {
    Object.defineProperty(C.prototype, Symbol.toStringTag, { value: C.name, configurable: true });
  }

  const inOrder = () => [...active.values()].sort((a, b) => a._no - b._no);
  Object.assign(env.methods, {
    animate(keyframes, options) {
      const a = new Animation(new KeyframeEffect(own(this, Element), keyframes, options));
      if (options && typeof options === 'object') {
        if (options.id !== undefined) a.id = String(options.id);
        if (options.timeline !== undefined) a.timeline = options.timeline;
      }
      a.play();
      return a;
    },
    getAnimations(options) {
      const under = options && options.subtree;
      return inOrder().filter(({ _effect: e }) => (e._target === this && (under || !e._pseudo)) || (under && this.contains(e._target)));
    },
  });
  document.getAnimations = () => inOrder().filter((a) => a._effect._target.isConnected);
  Object.defineProperty(document, 'timeline', { value: timeline, configurable: true });
  return { flush: tell, globals: { Animation, AnimationEffect, KeyframeEffect, AnimationTimeline, DocumentTimeline, AnimationPlaybackEvent } };
};
