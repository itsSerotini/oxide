'use strict';

// `DOMMatrix` and `DOMPoint` (Geometry Interfaces). Evaluated before the prelude, which
// calls it. `parse`: a CSS `transform` as [a, b, c, d, e, f], 16 numbers, or null.
globalThis.__oxide_matrix = function ({ parse, DOMException }) {
  // Sixteen numbers, column by column, as `m11` to `m44`.
  const NAMES = [1, 2, 3, 4].flatMap((i) => [1, 2, 3, 4].map((j) => `m${i}${j}`));
  const FLAT = { a: 0, b: 1, c: 4, d: 5, e: 12, f: 13 };
  const identity = () => [1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1];
  const IS_3D = [2, 3, 6, 7, 8, 9, 11, 14];
  const from6 = ([a, b, c, d, e, f]) => [a, b, 0, 0, c, d, 0, 0, 0, 0, 1, 0, e, f, 0, 1];
  const isFlat = (m) => IS_3D.every((i) => m[i] === 0) && m[10] === 1 && m[15] === 1;
  // a·b: what `b` moves, `a` moves after.
  const times = (a, b) => {
    const out = new Array(16);
    for (let c = 0; c < 4; c++) {
      for (let r = 0; r < 4; r++) {
        out[c * 4 + r] = a[r] * b[c * 4] + a[4 + r] * b[c * 4 + 1] + a[8 + r] * b[c * 4 + 2] + a[12 + r] * b[c * 4 + 3];
      }
    }
    return out;
  };
  const moved = (x, y, z) => { const m = identity(); [m[12], m[13], m[14]] = [x, y, z]; return m; };
  const scaled = (x, y, z) => { const m = identity(); [m[0], m[5], m[10]] = [x, y, z]; return m; };
  const turned = (x, y, z, degrees) => {
    const l = Math.hypot(x, y, z), m = identity();
    if (!l) return m;
    [x, y, z] = [x / l, y / l, z / l];
    const t = (degrees * Math.PI) / 180, s = Math.sin(t), c = Math.cos(t), k = 1 - c;
    [m[0], m[1], m[2]] = [x * x * k + c, x * y * k + z * s, x * z * k - y * s];
    [m[4], m[5], m[6]] = [x * y * k - z * s, y * y * k + c, y * z * k + x * s];
    [m[8], m[9], m[10]] = [x * z * k + y * s, y * z * k - x * s, z * z * k + c];
    return m;
  };
  function inverse(m) {
    // Gauss-Jordan, on rows of [m | 1].
    const rows = [0, 1, 2, 3].map((r) => [m[r], m[4 + r], m[8 + r], m[12 + r], ...[0, 1, 2, 3].map((c) => (c === r ? 1 : 0))]);
    for (let c = 0; c < 4; c++) {
      let best = c;
      for (let r = c + 1; r < 4; r++) if (Math.abs(rows[r][c]) > Math.abs(rows[best][c])) best = r;
      if (!(Math.abs(rows[best][c]) > 0) || !Number.isFinite(rows[best][c])) return null;
      [rows[c], rows[best]] = [rows[best], rows[c]];
      const by = rows[c][c];
      for (let i = 0; i < 8; i++) rows[c][i] /= by;
      for (let r = 0; r < 4; r++) {
        if (r === c) continue;
        const k = rows[r][c];
        for (let i = 0; i < 8; i++) rows[r][i] -= k * rows[c][i];
      }
    }
    return NAMES.map((_, i) => rows[i % 4][4 + Math.floor(i / 4)]);
  }
  function numbers(v) {
    const list = Array.from(v, Number);
    if (list.length === 6) return { m: from6(list), flat: true };
    if (list.length === 16) return { m: list, flat: false };
    throw new TypeError('The sequence must contain 6 elements for a 2D matrix or 16 elements for a 3D matrix.');
  }
  function read(init) {
    if (init === undefined) return { m: identity(), flat: true };
    if (init instanceof DOMMatrixReadOnly) return { m: [...init._m], flat: init.is2D };
    if (init !== null && typeof init === 'object' && typeof init[Symbol.iterator] === 'function') return numbers(init);
    const text = String(init).trim();
    if (text === '' || text === 'none') return { m: identity(), flat: true };
    const list = parse(text);
    if (!list) throw new DOMException(`Failed to parse '${text}'.`, 'SyntaxError');
    return numbers(list);
  }
  function fromInit(o = {}) {
    if (o instanceof DOMMatrixReadOnly) return { m: [...o._m], flat: o.is2D };
    const m = identity();
    for (const [k, i] of Object.entries(FLAT)) if (o[k] !== undefined) m[i] = Number(o[k]);
    NAMES.forEach((k, i) => { if (o[k] !== undefined) m[i] = Number(o[k]); });
    const flat = o.is2D === undefined ? isFlat(m) : !!o.is2D;
    if (flat && !isFlat(m)) throw new TypeError('The is2D member is set to true but the input matrix is a 3d matrix.');
    return { m, flat };
  }

  class DOMMatrixReadOnly {
    constructor(init) {
      const { m, flat } = read(init);
      Object.defineProperties(this, { _m: { value: m, writable: true }, _flat: { value: flat, writable: true } });
    }
    static _of(m, flat) { const out = new this(); out._m = m; out._flat = flat; return out; }
    static fromMatrix(o) { const { m, flat } = fromInit(o); return this._of(m, flat); }
    static fromFloat32Array(a) { return new this([...a]); }
    static fromFloat64Array(a) { return new this([...a]); }
    get is2D() { return this._flat; }
    get isIdentity() { return identity().every((v, i) => v === this._m[i]); }
    _with(m, flat = true) { return DOMMatrix._of(times(this._m, m), this._flat && flat); }
    multiply(other) { const o = fromInit(other); return this._with(o.m, o.flat); }
    translate(x = 0, y = 0, z = 0) { return this._with(moved(+x, +y, +z), !+z); }
    scale(x = 1, y = x, z = 1, ox = 0, oy = 0, oz = 0) {
      return this._with(times(times(moved(+ox, +oy, +oz), scaled(+x, +y, +z)), moved(-ox, -oy, -oz)), +z === 1 && !+oz);
    }
    scale3d(by = 1, ox = 0, oy = 0, oz = 0) { return this.scale(by, by, by, ox, oy, oz); }
    scaleNonUniform(x = 1, y = 1) { return this.scale(x, y); }
    rotate(x = 0, y, z) {
      if (y === undefined && z === undefined) [x, y, z] = [0, 0, x];
      [x, y, z] = [+x || 0, +y || 0, +z || 0];
      return this._with(times(times(turned(0, 0, 1, z), turned(0, 1, 0, y)), turned(1, 0, 0, x)), !x && !y);
    }
    rotateFromVector(x = 0, y = 0) { return this._with(turned(0, 0, 1, (Math.atan2(+y, +x) * 180) / Math.PI)); }
    rotateAxisAngle(x = 0, y = 0, z = 0, angle = 0) { return this._with(turned(+x, +y, +z, +angle), !+x && !+y); }
    skewX(by = 0) { const m = identity(); m[4] = Math.tan((by * Math.PI) / 180); return this._with(m); }
    skewY(by = 0) { const m = identity(); m[1] = Math.tan((by * Math.PI) / 180); return this._with(m); }
    flipX() { return this._with(scaled(-1, 1, 1)); }
    flipY() { return this._with(scaled(1, -1, 1)); }
    inverse() {
      const m = inverse(this._m);
      return m ? DOMMatrix._of(m, this._flat) : DOMMatrix._of(new Array(16).fill(NaN), false);
    }
    transformPoint(p = {}) {
      const { x = 0, y = 0, z = 0, w = 1 } = p, m = this._m;
      const at = (r) => m[r] * x + m[4 + r] * y + m[8 + r] * z + m[12 + r] * w;
      return new DOMPoint(at(0), at(1), at(2), at(3));
    }
    toFloat32Array() { return new Float32Array(this._m); }
    toFloat64Array() { return new Float64Array(this._m); }
    toString() {
      if (!this._m.every(Number.isFinite)) throw new DOMException('The matrix has a value that is not finite.', 'InvalidStateError');
      return this._flat ? `matrix(${Object.values(FLAT).map((i) => this._m[i]).join(', ')})` : `matrix3d(${this._m.join(', ')})`;
    }
    toJSON() {
      const out = {};
      for (const k of [...Object.keys(FLAT), ...NAMES, 'is2D', 'isIdentity']) out[k] = this[k];
      return out;
    }
  }
  class DOMMatrix extends DOMMatrixReadOnly {
    _take(other) { this._m = other._m; this._flat = other._flat; return this; }
    multiplySelf(other) { return this._take(this.multiply(other)); }
    preMultiplySelf(other) { const o = fromInit(other); return this._take(DOMMatrix._of(times(o.m, this._m), this._flat && o.flat)); }
    translateSelf(...a) { return this._take(this.translate(...a)); }
    scaleSelf(...a) { return this._take(this.scale(...a)); }
    scale3dSelf(...a) { return this._take(this.scale3d(...a)); }
    rotateSelf(...a) { return this._take(this.rotate(...a)); }
    rotateFromVectorSelf(...a) { return this._take(this.rotateFromVector(...a)); }
    rotateAxisAngleSelf(...a) { return this._take(this.rotateAxisAngle(...a)); }
    skewXSelf(by) { return this._take(this.skewX(by)); }
    skewYSelf(by) { return this._take(this.skewY(by)); }
    invertSelf() { return this._take(this.inverse()); }
    setMatrixValue(text) { return this._take(new DOMMatrix(String(text))); }
  }
  for (const [k, i] of [...Object.entries(FLAT), ...NAMES.map((k, i) => [k, i])]) {
    const get = function () { return this._m[i]; };
    Object.defineProperty(DOMMatrixReadOnly.prototype, k, { get, enumerable: true, configurable: true });
    const set = function (v) {
      this._m[i] = Number(v);
      if (IS_3D.includes(i) ? this._m[i] !== 0 : (i === 10 || i === 15) && this._m[i] !== 1) this._flat = false;
    };
    Object.defineProperty(DOMMatrix.prototype, k, { get, set, enumerable: true, configurable: true });
  }

  class DOMPointReadOnly {
    constructor(x = 0, y = 0, z = 0, w = 1) {
      Object.defineProperty(this, '_p', { value: [Number(x), Number(y), Number(z), Number(w)] });
    }
    static fromPoint(p = {}) { return new this(p.x, p.y, p.z, p.w); }
    matrixTransform(m) { return DOMMatrixReadOnly.fromMatrix(m).transformPoint(this); }
    toJSON() { const { x, y, z, w } = this; return { x, y, z, w }; }
  }
  class DOMPoint extends DOMPointReadOnly {}
  ['x', 'y', 'z', 'w'].forEach((k, i) => {
    const get = function () { return this._p[i]; };
    Object.defineProperty(DOMPointReadOnly.prototype, k, { get, enumerable: true, configurable: true });
    Object.defineProperty(DOMPoint.prototype, k, { get, set(v) { this._p[i] = Number(v); }, enumerable: true, configurable: true });
  });
  return { DOMMatrixReadOnly, DOMMatrix, DOMPointReadOnly, DOMPoint };
};
