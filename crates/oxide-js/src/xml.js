'use strict';

// XML (`DOMParser`, `responseXML`): what SVG signs, feeds and maps come as. Evaluated before
// the prelude, which calls it with what makes nodes. Only well-formed documents have a tree.
globalThis.__oxide_xml = function ({ element, text, comment, append, attribute }) {
  const XML_NS = 'http://www.w3.org/XML/1998/namespace', XMLNS_NS = 'http://www.w3.org/2000/xmlns/';
  const NAMED = { amp: '&', lt: '<', gt: '>', quot: '"', apos: "'" };
  const NAME = /[:A-Z_a-z\u00C0-\uFFFD][-.0-9:A-Z_a-z\u00B7-\uFFFD]*/y;
  const SPACE = /[ \t\r\n]*/y;
  // Deeper than any real document, and less than would exhaust the stack elsewhere.
  const MAX_DEPTH = 1000;

  // The root element's node, or a string that says what is wrong.
  function parse(source) {
    const src = source.replace(/^\uFEFF/, '').replace(/\r\n?/g, '\n');
    let at = 0, root = null;
    const wrong = (why) => { throw new SyntaxError(`error on line ${src.slice(0, at).split('\n').length}: ${why}`); };
    const read = (re) => { re.lastIndex = at; const m = re.exec(src); if (m) at = re.lastIndex; return m && m[0]; };
    const until = (end, what) => { const i = src.indexOf(end, at); if (i < 0) wrong(`${what} not finished`); const s = src.slice(at, i); at = i + end.length; return s; };
    const plain = (s) => (s.includes('&') ? s.replace(/&(?:#(\d+)|#x([\da-fA-F]+)|([^;&\s]+))?;?/g, (all, dec, hex, name) => {
      if (!all.endsWith(';')) wrong('an ampersand on its own');
      if (name !== undefined) return Object.hasOwn(NAMED, name) ? NAMED[name] : wrong(`Entity '${name}' not defined`);
      const code = dec !== undefined ? parseInt(dec, 10) : parseInt(hex, 16);
      return code > 0 && code <= 0x10FFFF ? String.fromCodePoint(code) : wrong('no such character');
    }) : s);
    const open = []; // { node, name, spaces }
    const top = () => open[open.length - 1];

    function doctype() {
      for (let depth = 0; at < src.length; at++) {
        const c = src[at];
        if (c === '"' || c === "'") { at++; until(c, 'a declaration'); at--; }
        else if (c === '[') depth++;
        else if (c === ']') depth--;
        else if (c === '>' && depth <= 0) { at++; return; }
      }
      wrong('a declaration not finished');
    }
    function start() {
      const name = read(NAME) || wrong('a name is missing');
      let spaces = top() ? top().spaces : { xml: XML_NS, '': null };
      const attributes = new Map();
      for (;;) {
        const gap = read(SPACE);
        if (src[at] === '>' || src.startsWith('/>', at)) break;
        const key = (gap && read(NAME)) || wrong(`attributes of '${name}'`);
        read(SPACE);
        if (src[at++] !== '=') wrong(`attribute '${key}' has no value`);
        read(SPACE);
        const quote = src[at++];
        if (quote !== '"' && quote !== "'") wrong(`the value of '${key}' has no quotes`);
        const value = until(quote, `the value of '${key}'`);
        if (value.includes('<')) wrong(`'<' in the value of '${key}'`);
        if (attributes.has(key)) wrong(`Attribute ${key} redefined`);
        attributes.set(key, plain(value.replace(/[\t\n]/g, ' ')));
      }
      for (const [k, v] of attributes) {
        const prefix = k === 'xmlns' ? '' : k.startsWith('xmlns:') ? k.slice(6) : null;
        if (prefix !== null) spaces = { __proto__: spaces, [prefix]: v || null };
      }
      const space = (n) => {
        const i = n.indexOf(':'), prefix = i < 0 ? '' : n.slice(0, i);
        if (!(prefix in spaces) || prefix === '__proto__') wrong(`Namespace prefix ${prefix} is not defined`);
        return spaces[prefix];
      };
      const node = element(space(name), name);
      for (const [k, v] of attributes) {
        if (k.includes(':') && !k.startsWith('xmlns:')) space(k);
        attribute(node, k.startsWith('xmlns') ? XMLNS_NS : null, k, v);
      }
      if (top()) append(top().node, node);
      else if (root === null) root = node;
      else wrong('Extra content at the end of the document');
      if (src[at] === '/') { at += 2; return; }
      at++;
      if (open.length >= MAX_DEPTH) wrong('nested too deeply');
      open.push({ node, name, spaces });
    }

    try {
      while (at < src.length) {
        const lt = src.indexOf('<', at), end = lt < 0 ? src.length : lt;
        if (end > at) {
          const run = src.slice(at, end);
          if (top()) append(top().node, text(plain(run)));
          else if (/[^ \t\n]/.test(run)) wrong(root === null ? "Start tag expected, '<' not found" : 'Extra content at the end of the document');
          at = end;
          continue;
        }
        at++;
        if (src.startsWith('!--', at)) {
          at += 3;
          const c = until('-->', 'a comment');
          if (top()) append(top().node, comment(c));
        } else if (src.startsWith('![CDATA[', at) && top()) {
          at += 8;
          append(top().node, text(until(']]>', 'CDATA')));
        } else if (src.startsWith('!DOCTYPE', at) && root === null) {
          doctype();
        } else if (src[at] === '?') {
          until('?>', 'an instruction');
        } else if (src[at] === '/') {
          at++;
          const name = read(NAME);
          read(SPACE);
          if (!top() || top().name !== name || src[at] !== '>') wrong(`Opening and ending tag mismatch: ${top() ? top().name : ''} and ${name}`);
          at++;
          open.pop();
        } else start();
      }
      if (open.length) wrong(`'${top().name}' is not closed`);
      if (root === null) wrong('Document is empty');
      return root;
    } catch (e) {
      if (e instanceof SyntaxError) return e.message;
      throw e;
    }
  }
  return parse;
};
