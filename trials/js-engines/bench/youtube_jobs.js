// Shaped like YouTube's scheduled jobs: ES5-style classes from a compiler, jobs run through
// `Function.prototype.apply`, promise chains, iterators stepped by hand, data-bound
// objects of many shapes, string keys, JSON, Map and Set. Our own code, not YouTube's.
(function () {
  "use strict";
  var __extends = function (d, b) { for (var k in b) if (Object.prototype.hasOwnProperty.call(b, k)) d[k] = b[k]; d.prototype = Object.create(b.prototype); d.prototype.constructor = d; };
  function values(a) { var i = 0; return { next: function () { return i < a.length ? { done: false, value: a[i++] } : { done: true, value: void 0 }; } }; }
  function Emitter() { this.listeners = {}; this.depth = 0; }
  Emitter.prototype.on = function (n, f) { (this.listeners[n] || (this.listeners[n] = [])).push(f); return this; };
  Emitter.prototype.emit = function (n) {
    var args = Array.prototype.slice.call(arguments, 1), l = this.listeners[n] || [];
    for (var it = values(l), s = it.next(); !s.done; s = it.next()) s.value.apply(this, args);
  };
  function Component(data) { Emitter.call(this); this.data = data; this.props = {}; this.dirty = false; this.children = []; }
  __extends(Component, Emitter);
  Component.prototype.setProp = function (k, v) {
    var old = this.props[k];
    if (old !== v) { this.props[k] = v; this.dirty = true; this.emit("change", k, v, old); }
  };
  Component.prototype.render = function () {
    var out = [], self = this;
    Object.keys(this.props).forEach(function (k) { out.push(k + "=" + self.props[k]); });
    for (var i = 0; i < this.children.length; i++) out.push(this.children[i].render());
    this.dirty = false;
    return "<" + this.data.type + " " + out.join(" ") + ">";
  };
  function Scheduler() { this.queues = [[], [], []]; this.ran = 0; }
  Scheduler.prototype.add = function (f, p, ctx, args) { this.queues[p].push({ f: f, ctx: ctx, args: args, id: this.ran }); };
  Scheduler.prototype.flush = function () {
    for (var p = 0; p < 3; p++) {
      var q = this.queues[p]; this.queues[p] = [];
      for (var i = 0; i < q.length; i++) { try { q[i].f.apply(q[i].ctx, q[i].args); } catch (e) { this.err = e; } finally { this.ran++; } }
    }
  };
  var types = ["video", "channel", "playlist", "shelf", "badge", "menu", "thumb", "text"];
  function makeData(i) {
    var d = { type: types[i % 8], id: "id" + i, title: { runs: [{ text: "Title " + i }, { text: " part" }] } };
    d["k" + (i % 24)] = i; if (i % 3) d.badges = [{ label: "new" }, { label: "4K" }]; if (i % 2) d.views = { simpleText: i + " views" };
    return d;
  }
  function textOf(t) { return t ? t.simpleText || (t.runs || []).map(function (r) { return r.text; }).join("") : ""; }
  var state = { hash: 0, jobs: 0, renders: 0 };
  globalThis.__jobs = state;
  // Kept between jobs, so the heap has long-lived objects as a page's does.
  var index = new Map(), seen = new Set(), round = 0;
  globalThis.__runJobs = function (rounds) {
    var sched = new Scheduler();
    for (var n = 0; n < rounds; n++) {
      let r = round++;
      if (index.size > 2000) { index.clear(); seen.clear(); }
      var response = JSON.parse(JSON.stringify({ items: Array.from({ length: 40 }, function (_, i) { return makeData(r * 40 + i); }) }));
      var root = new Component({ type: "root" });
      response.items.forEach(function (d) {
        var c = new Component(d);
        c.on("change", function (k, v) { state.hash = (state.hash * 31 + k.length + String(v).length) | 0; });
        root.children.push(c); index.set(d.id, c);
        sched.add(function (a, b) {
          this.setProp("title", textOf(a.title)); this.setProp("views", textOf(a.views)); this.setProp("rank", b);
          var badges = a.badges;
          if (badges) for (var it = badges[Symbol.iterator](), s = it.next(); !s.done; s = it.next()) this.setProp("badge-" + s.value.label, true);
          state.jobs++;
        }, d.id.length % 3, c, [d, r]);
        Promise.resolve(d).then(function (x) { seen.add(x.id); return index.get(x.id); }).then(function (x) { x.setProp("seen", seen.size); state.jobs++; });
      });
      sched.flush();
      state.hash = (state.hash * 33 + root.render().length) | 0; state.renders++;
    }
  };
})();
