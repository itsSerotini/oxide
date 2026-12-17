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
