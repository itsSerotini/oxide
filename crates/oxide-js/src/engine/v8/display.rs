//! Values as a console shows them.

use v8::{Local, PinScope};

/// How deep nested objects and arrays are shown, and how many members of each.
const DEPTH: usize = 2;
const MEMBERS: u32 = 50;

pub(super) fn display<'s>(scope: &mut PinScope<'s, '_>, v: Local<'s, v8::Value>) -> String {
    // A getter or `toString` that throws only spoils its own member.
    v8::tc_scope!(let tc, scope);
    show(tc, v, DEPTH)
}

fn show<'s>(scope: &mut PinScope<'s, '_>, v: Local<'s, v8::Value>, depth: usize) -> String {
    if v.is_string() {
        return format!("{:?}", v.to_rust_string_lossy(scope));
    }
    let Ok(o) = Local::<v8::Object>::try_from(v) else { return text(scope, v) };
    if v.is_native_error() || v.is_date() || v.is_reg_exp() || v.is_promise() {
        return text(scope, v);
    }
    if let Ok(f) = Local::<v8::Function>::try_from(v) {
        return match f.get_name(scope).to_rust_string_lossy(scope) {
            n if n.is_empty() => "[Function (anonymous)]".into(),
            n => format!("[Function: {n}]"),
        };
    }
    if let Ok(a) = Local::<v8::Array>::try_from(v) {
        if depth == 0 {
            return format!("Array({})", a.length());
        }
        let items = (0..a.length().min(MEMBERS)).map(|i| match a.get_index(scope, i) {
            Some(v) => show(scope, v, depth - 1),
            None => "?".into(),
        });
        return brackets('[', items.collect(), a.length(), ']');
    }
    let class = match o.get_constructor_name().to_rust_string_lossy(scope) {
        c if c == "Object" => String::new(),
        c => format!("{c} "),
    };
    if depth == 0 {
        return format!("{class}{{…}}");
    }
    let Some(names) = o.get_own_property_names(scope, Default::default()) else { return text(scope, v) };
    let mut items = Vec::new();
    for i in 0..names.length().min(MEMBERS) {
        let Some(k) = names.get_index(scope, i) else { break };
        let value = match o.get(scope, k) {
            Some(v) => show(scope, v, depth - 1),
            None => "?".into(),
        };
        items.push(format!("{}: {value}", k.to_rust_string_lossy(scope)));
    }
    format!("{class}{}", brackets('{', items, names.length(), '}'))
}

fn text<'s>(scope: &mut PinScope<'s, '_>, v: Local<'s, v8::Value>) -> String {
    v.to_detail_string(scope).map(|s| s.to_rust_string_lossy(scope)).unwrap_or_default()
}

fn brackets(open: char, items: Vec<String>, total: u32, close: char) -> String {
    let more = if total as usize > items.len() { ", …" } else { "" };
    if items.is_empty() { format!("{open}{close}") } else { format!("{open} {}{more} {close}", items.join(", ")) }
}
