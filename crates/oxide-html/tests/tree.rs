use oxide_html::parse;

fn dump(html: &str) -> String {
    parse(html).dump()
}

fn norm(s: &str) -> String {
    s.lines().map(str::trim_end).filter(|l| !l.trim().is_empty()).collect::<Vec<_>>().join("\n")
}

#[track_caller]
fn assert_tree(html: &str, expected: &str) {
    let got = norm(&dump(html));
    let want = norm(expected);
    assert_eq!(got, want, "\n--- got ---\n{got}\n--- want ---\n{want}");
}

#[test]
fn implied_html_head_body() {
    assert_tree(
        "<title>T</title><p>Hi",
        r#"
<html>
  <head>
    <title>
      "T"
  <body>
    <p>
      "Hi"
"#,
    );
}

#[test]
fn doctype_and_whitespace() {
    assert_tree(
        "<!DOCTYPE html>\n<html>\n<head></head>\n<body>x</body></html>\n",
        r#"
<!DOCTYPE html>
<html>
  <head>
  "\n"
  <body>
    "x\n"
"#,
    );
}

#[test]
fn p_auto_closes_on_block() {
    assert_tree(
        "<p>one<div>two</div><p>three<p>four",
        r#"
<html>
  <head>
  <body>
    <p>
      "one"
    <div>
      "two"
    <p>
      "three"
    <p>
      "four"
"#,
    );
}

#[test]
fn list_items_close_each_other() {
    assert_tree(
        "<ul><li>a<li>b<ul><li>c</ul><li>d</ul>",
        r#"
<html>
  <head>
  <body>
    <ul>
      <li>
        "a"
      <li>
        "b"
        <ul>
          <li>
            "c"
      <li>
        "d"
"#,
    );
}

#[test]
fn void_elements_and_stray_end_tags() {
    assert_tree(
        "<div>a<br>b<img src=x></span>c</div></p>",
        r#"
<html>
  <head>
  <body>
    <div>
      "a"
      <br>
      "b"
      <img src="x">
      "c"
    <p>
"#,
    );
}

#[test]
fn misnested_inline_recovers() {
    assert_tree(
        "<p><b>bold <i>both</b> italic?</i></p>",
        r#"
<html>
  <head>
  <body>
    <p>
      <b>
        "bold "
        <i>
          "both"
      <i>
        " italic?"
"#,
    );
}

#[test]
fn implied_table_sections() {
    assert_tree(
        "<table><tr><td>1<td>2<tr><th>3</table>",
        r#"
<html>
  <head>
  <body>
    <table>
      <tbody>
        <tr>
          <td>
            "1"
          <td>
            "2"
        <tr>
          <th>
            "3"
"#,
    );
}

#[test]
fn raw_text_and_head_after_body_start() {
    assert_tree(
        "<style>p > a { color: red }</style><script>if(a<b){}</script><p>x",
        r#"
<html>
  <head>
    <style>
      "p > a { color: red }"
    <script>
      "if(a<b){}"
  <body>
    <p>
      "x"
"#,
    );
}

#[test]
fn headings_close_open_headings() {
    assert_tree(
        "<h1>a<h2>b</h2>",
        r#"
<html>
  <head>
  <body>
    <h1>
      "a"
    <h2>
      "b"
"#,
    );
}

#[test]
fn nested_anchors_are_split() {
    assert_tree(
        "<a href=1>x<a href=2>y</a>",
        r#"
<html>
  <head>
  <body>
    <a href="1">
      "x"
    <a href="2">
      "y"
"#,
    );
}

#[test]
fn svg_self_closing_children() {
    assert_tree(
        "<svg><path d=\"M0\"/><circle r=1 /></svg><p>after",
        r#"
<html>
  <head>
  <body>
    <svg>
      <path d="M0">
      <circle r="1">
    <p>
      "after"
"#,
    );
}

#[test]
fn title_and_ids() {
    let d = parse("<title>  Hello\n  World </title><div id=main class='a b'></div>");
    assert_eq!(d.title().as_deref(), Some("Hello World"));
    let div = d.find_element("div").unwrap();
    let e = d.element(div).unwrap();
    assert_eq!(e.id.as_deref(), Some("main"));
    assert!(e.has_class("a") && e.has_class("b"));
}

#[test]
fn never_panics_on_garbage() {
    for s in [
        "",
        "<",
        "</",
        "<!",
        "<!-",
        "<!--",
        "&",
        "&#",
        "&#x",
        "<a",
        "<a b",
        "<a b=",
        "<a b='",
        "</a",
        "<table><td>",
        "</p></p></li>",
        "<html><html><body><body>",
        "<select><option>a<option>b",
        "<p><table><p></table>",
        "\u{FEFF}<p>bom",
        "<!DOCTYPE",
        "<![CDATA[x",
        "<?xml?>",
    ] {
        let _ = parse(s).dump();
    }
}

#[test]
fn formatting_around_blocks_is_split() {
    assert_tree(
        "<!doctype html><a href=x>1<div>2<p>3</a>4",
        r#"
<!DOCTYPE html>
<html>
  <head>
  <body>
    <a href="x">
      "1"
    <div>
      <a href="x">
        "2"
      <p>
        <a href="x">
          "3"
        "4"
"#,
    );
}

#[test]
fn what_a_table_cannot_hold_goes_in_front() {
    assert_tree(
        "<!doctype html><table>a<tr><div>b</div><td>c</table>",
        r#"
<!DOCTYPE html>
<html>
  <head>
  <body>
    "a"
    <div>
      "b"
    <table>
      <tbody>
        <tr>
          <td>
            "c"
"#,
    );
}

#[test]
fn doctypes_choose_the_mode() {
    let quirks = |s: &str| !parse(s).has_doctype;
    assert!(quirks("<p>") && quirks("<!DOCTYPE HTML PUBLIC \"-//W3C//DTD HTML 4.01 Transitional//EN\"><p>") && quirks("<!doctype x>"));
    assert!(!quirks("<!doctype html>"));
    assert!(!quirks("<!DOCTYPE HTML PUBLIC \"-//W3C//DTD HTML 4.01 Transitional//EN\" \"http://www.w3.org/TR/html4/loose.dtd\">"));
}

#[test]
fn fragments_know_their_context() {
    let mut d = parse("<!doctype html><table><tbody></table><select></select><div></div>");
    let mut set = |tag: &str, html: &str| {
        let n = d.find_element(tag).unwrap();
        d.set_inner_html(n, html);
        d.serialize(n, false)
    };
    assert_eq!(set("tbody", "<tr><td>1<td>2"), "<tr><td>1</td><td>2</td></tr>");
    assert_eq!(set("table", "<tr><td>1"), "<tbody><tr><td>1</td></tr></tbody>");
    assert_eq!(set("div", "<tr><td>1</td></tr><p>x"), "1<p>x</p>");
    assert_eq!(set("select", "<option>a<option>b"), "<option>a</option><option>b</option>");
}
