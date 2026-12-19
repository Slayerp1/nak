use nak_abi::element::{
    A11Y_EXPANDABLE, A11Y_EXPANDED, CONTAINER_MODE_MASK, CONTAINER_PARAGRAPH, FONT_BOLD, FONT_ITALIC, FONT_MONO,
    FONT_STRIKETHROUGH, HEADING_LEVEL_SHIFT, ROLE_BUTTON, ROLE_CODE, ROLE_HEADING, ROLE_IMAGE, ROLE_LINK, ROLE_LIST,
    ROLE_LIST_ITEM, ROLE_NONE, ROLE_QUOTE, ROLE_TABLE,
};
use nak_abi::frame::FRAME_INPUT_ROUTE_CHANGED;

use crate::sandbox::MAX_FRAME_INSTRUCTIONS;

use super::documents::{document, open_document, wait_for_text, wait_until};
use super::*;

#[path = "../../../../guests/viewer/src/weights.rs"]
mod weights;

const FILE_BLOCK_BYTES: usize = 16 << 20;
pub(super) const PAGE_ARENA_BYTES: usize = 46 << 20;
const LETTERS: &str = "<p>a b c d e f g h i j k l m n o p q r s t u v w x y z a b c d e f g h i j k l m n o p q r s t u v w x y z a b c d\n\n";
const WIDE_TABLE: &str = "\
    |a|a|a|a|a|a|a|a|a|a|a|a|a|a|a|a|a|a|a|a|\n\
    |-|-|-|-|-|-|-|-|-|-|-|-|-|-|-|-|-|-|-|-|\n\
    |a|a|a|a|a|a|a|a|a|a|a|a|a|a|a|a|a|a|a|a|\n\
    |a|a|a|a|a|a|a|a|a|a|a|a|a|a|a|a|a|a|a|a|\n\
    |a|a|a|a|a|a|a|a|a|a|a|a|a|a|a|a|a|a|a|a|\n\
    \n";
/// Headroom for documents mixing markup differently from the fitted units.
const MAX_FIRST_FRAME: u32 = MAX_FRAME_INSTRUCTIONS / 100 * 93;
#[rustfmt::skip]
const PAGE_UNITS: [(&str, &str); 60] = [
    ("paragraphs",          "ab\n\n"),
    ("line ends",           "\n"),
    ("entities",            "&amp; "),
    ("mixed",               "a **b** c `d` e [f](g) h "),
    ("links",               "[a](b) "),
    ("touching links",      "[a](b)"),
    ("table",               "|a|b|c|d|\n|-|-|-|-|\n|a|b|c|d|\n|a|b|c|d|\n\n"),
    ("wide table",          WIDE_TABLE),
    ("open brackets",       "["),
    ("closed brackets",     "]"),
    ("code",                "`a` "),
    ("bold",                "**a** "),
    ("stars",               "*a"),
    ("italic",              "_a_ "),
    ("struck",              "~~a~~ "),
    ("pictures",            "![a](b)"),
    ("list",                "- a\n"),
    ("nested lists",        "- a\n  - b\n"),
    ("numbers",             "1. a\n"),
    ("rules in items",      "1. ---\n"),
    ("quotes",              "> a\n\n"),
    ("quote marks",         ">"),
    ("headings",            "# a\n"),
    ("empty headings",      "#\n"),
    ("backslashes",         "\\*"),
    ("html",                "<p>\n\n"),
    ("angles",              "<"),
    ("addresses in angles", "<http://a.b> "),
    ("references",          "[a]\n\n[a]: b\n\n"),
    ("definitions",         "[a]: /b\n"),
    ("fences",              "```\na\n```\n\n"),
    ("rules",               "---\n\n"),
    ("tasks",               "- [ ] a\n"),
    ("hard breaks",         "a  \n"),
    ("escapes",             "\\="),
    ("old line ends",       "a\r\r"),
    ("tabs",                "\ta\n"),
    ("bare http",           "http://a "),
    ("bare www",            "www.a.b "),
    ("open hosts",          "_www.a"),
    ("nul",                 "\0"),
    ("plain",               "word "),
    ("indented code",       "    word"),
    ("colons",              "    ::"),
    ("bold tags",           "<b>a</b> "),
    ("break tags",          "a<br>"),
    ("picture tags",        "<img src=\"a.png\" width=\"1\" height=\"2\" alt=\"x\" align=\"left\"> "),
    ("link tags",           "<a href=\"b\">c</a> "),
    ("aligned groups",      "<div align=\"center\">\n\na\n\nb\n\nc\n\n</div>\n\n"),
    ("details",             "<details><summary>a</summary>\n\nb\n\n</details>\n\n"),
    ("entities of a block", "<p>&amp;&amp;&amp;&amp;</p>\n\n"),
    ("open tags",           "<a "),
    ("words of a block",    "<p>word word word word word word word word word word word word word</p>\n\n"),
    ("item tags",           "<li>a"),
    ("cell tags",           "<td>a"),
    ("blocks of text",      "<pre>a</pre>\n\n"),
    ("scripts",             "<script>a</script>\n\n"),
    ("empty details",       "<details></details>"),
    ("letters of a block",  LETTERS),
    ("old anchors",         "<a name=\"a\"></a>\n# a\n"),
];
const TOO_LARGE: &str = "This page is too large to format, so it is shown as plain text.";

// Catches block kinds whose text is lost, duplicated, or merged with neighbors, and front matter leaking into output.
#[test]
fn a_page_of_every_kind_draws_each_text_once_in_its_order() {
    let source = "\
---
title: hidden
---
# One *two* `three`

Plain &amp; entity,\\
next line. ![gone](no.png)

> [!TIP]
> Quoted

- tight
  1. inner
- [x] done

7. seven

   more
9. eight

```rust
let a = 1;

```

| a | b |
| - | - |
| 1 | 2 |

<div>html</div>

---

last";
    let texts = draw_page("page-kinds", "a.md", source);
    let expected = [
        "One ",
        "two",
        " ",
        "three",
        "Plain & entity,\nnext line. ",
        "Tip",
        "Quoted",
        "\u{2022}",
        "tight",
        "1.",
        "inner",
        "\u{2713}",
        "done",
        "7.",
        "seven",
        "more",
        "8.",
        "eight",
        "let a = 1;\n",
        "a",
        "b",
        "1",
        "2",
        "html",
        "last",
    ];
    assert_eq!(texts, expected);
}

// Catches heading slugs diverging from GitHub (duplicates, punctuation, symbols, and inline images). Rows through the
// apostrophe case come from `github-slugger` fixtures.
#[test]
fn headings_take_the_ids_of_github() {
    let rows = [
        ("alpha", "alpha"),
        ("alpha", "alpha-1"),
        ("echo", "echo"),
        ("echo", "echo-1"),
        ("echo 1", "echo-1-1"),
        ("echo-1", "echo-1-2"),
        ("echo", "echo-2"),
        ("foxtrot-1", "foxtrot-1"),
        ("foxtrot", "foxtrot"),
        ("foxtrot", "foxtrot-2"),
        ("heading with a - dash", "heading-with-a---dash"),
        ("heading with an _ underscore", "heading-with-an-_-underscore"),
        (
            "exchange.bind_headers(exchange, routing [, bindCallback])",
            "exchangebind_headersexchange-routing--bindcallback",
        ),
        ("apostrophe\u{2019}s should be trimmed", "apostrophes-should-be-trimmed"),
        ("!!!", ""),
        ("Run `nak-pack` **now** & [here](b.md)", "run-nak-pack-now--here"),
        ("![logo](https://example.org/x.svg) Title", "-title"),
        ("⚙\u{FE0F} Settings", "\u{FE0F}-settings"),
        ("Σημειώσεις ½ e\u{301}", "σημειώσεις--e\u{301}"),
        ("ΟΔΗΓΙΕΣ ΧΡΗΣΗΣ", "οδηγιεσ-χρησησ"),
    ];
    let source: String = rows.iter().map(|(heading, _)| format!("## {heading}\n\n")).collect();
    let dir = TempDir::create("page-slugs");
    let shell = open_page(&dir, "a.md", &source);
    let solver = shell.view(0).solver();
    let is_heading = |element: &&UiElement| element.id != 0 && element.role != ROLE_LINK;
    let ids: Vec<u64> = solver
        .elements()
        .iter()
        .filter(is_heading)
        .map(|element| element.id)
        .collect();
    let expected: Vec<u64> = (rows.iter())
        .filter(|(_, slug)| !slug.is_empty())
        .map(|(_, slug)| id(slug))
        .collect();
    assert_eq!(ids, expected);
}

// Catches links resolving against the wrong folder, escaping the open folder, or dropping escapes or fragments, and bare
// web URLs absorbing trailing punctuation or matching inside code or links.
#[test]
fn links_resolve_against_their_page_and_bare_addresses_become_links_as_on_github() {
    let rows: [(&str, &[&str]); 29] = [
        ("[a](b.md)", &["/guide/b.md"]),
        ("[a](../c.md#x)", &["/c.md#x"]),
        ("[a](./sub/../d.md?q=1)", &["/guide/d.md?q=1"]),
        ("[a](../../up.md)", &[]),
        ("[a](/my%20notes.md)", &["/my%20notes.md"]),
        ("[a](</x/../my notes.md>)", &["/my%20notes.md"]),
        ("[a](<100% #1.md>)", &["/guide/100%25%20#1.md"]),
        ("[a](sub/)", &["/guide/sub/"]),
        ("[a](#part)", &["#part"]),
        ("[a](game.nak)", &["nak:/guide/game"]),
        ("[a](//example.org/x)", &[]),
        (
            "[a](https://example.org/(x)) <mailto:x@y.z>",
            &["https://example.org/(x)", "mailto:x@y.z"],
        ),
        ("<me@example.org>", &["mailto:me@example.org"]),
        ("[**bold** `code`](b.md)", &["/guide/b.md"]),
        (
            "[![Build](https://x.org/b.svg)](https://x.org/ci)",
            &["https://x.org/ci"],
        ),
        ("![Badge](https://x.org/b.svg)", &["https://x.org/b.svg"]),
        ("see https://a.org/x_y, ok", &["https://a.org/x_y"]),
        ("(http://a.org/(b)).", &["http://a.org/(b)"]),
        ("www.a.org/x?b=1", &["http://www.a.org/x?b=1"]),
        ("**https://a.org**", &["https://a.org"]),
        ("http://localhost:80", &["http://localhost:80"]),
        ("xhttp://a.org www.a_b.c_d www. http:// `https://a.org`", &[]),
        ("[see https://a.org](b.md)", &["/guide/b.md"]),
        ("[](empty.md)", &["/guide/empty.md"]),
        ("```\nhttps://a.org\n```", &[]),
        ("![see https://a.org](../../c.png)", &[]),
        ("![see https://a.org](https://x.org/c.png)", &["https://x.org/c.png"]),
        ("https://a.org/&amp;b", &["https://a.org/&b"]),
        ("HTTPS://A.org\nwww.b.org", &["HTTPS://A.org", "http://www.b.org"]),
    ];
    let source: String = rows.iter().map(|(text, _)| format!("{text}\n\n")).collect();
    let dir = TempDir::create("page-links");
    fs::create_dir(dir.path.join("guide")).unwrap();
    fs::write(dir.path.join("guide").join("a.md"), source).unwrap();
    let mut shell = Shell::new(View::open_document(&dir.path, "/guide/a.md", &build_idle_client()).unwrap());
    shell = open_route(&dir, "/guide/a.md", shell);
    wait_until(&mut shell, &mut FrameBuffers::new(), 0, "the links", |text| {
        text == "HTTPS://A.org"
    });
    let solver = shell.view(0).solver();
    let targets: Vec<&str> = (0..solver.elements().len())
        .filter_map(|index| solver.find_link(index))
        .map(|target| target.expect("the target is valid text"))
        .collect();
    let expected: Vec<&str> = rows.iter().flat_map(|(_, targets)| targets.iter().copied()).collect();
    assert_eq!(targets, expected);
    assert!(collect_texts(&shell).iter().any(|text| text == "/guide/empty.md"));
}

// Catches a leading rule and heading read as front matter, and front matter without an end that takes the page with it.
#[test]
fn only_a_block_of_keys_at_the_start_is_front_matter() {
    for (name, start, shows_start) in [
        ("keys", "---\ntitle: first\ntags:\n  - a\n---\n", false),
        ("key", "---\ntags:\n  - first\n---\n", false),
        ("heading", "---\n# first\n\n---\n", true),
        ("text", "---\nfirst line\n\n---\n", true),
        ("address", "---\nhttp://first.org\n\n---\n", true),
        ("open", "---\ntitle: first\n\n", true),
    ] {
        let texts = draw_page(&format!("page-front-{name}"), "a.md", &format!("{start}\nlast")).concat();
        assert_eq!(texts.contains("first"), shows_start, "{name}");
        assert!(texts.ends_with("last"), "{name}");
    }
}

// Catches run marks lost between the parser and the style of the element, and an inner mark closing one of its kind.
#[test]
fn the_marks_of_a_run_reach_its_element() {
    let shell = open_page(
        &TempDir::create("page-fonts"),
        "a.md",
        "a **b** *c* `d` ~~e~~ ***`f`*** **g *h **i** j* k** l",
    );
    let solver = shell.view(0).solver();
    for (text, marks) in [
        ("a ", 0),
        ("b", FONT_BOLD),
        ("c", FONT_ITALIC),
        ("d", FONT_MONO),
        ("e", FONT_STRIKETHROUGH),
        ("f", FONT_BOLD | FONT_ITALIC | FONT_MONO),
        ("h i j", FONT_BOLD | FONT_ITALIC),
        (" k", FONT_BOLD),
        (" l", 0),
    ] {
        let index = (0..solver.elements().len()).find(|&index| solver.element_text(index) == text);
        let font = solver.elements()[index.unwrap()].font_size;
        let all = FONT_BOLD | FONT_ITALIC | FONT_MONO | FONT_STRIKETHROUGH;
        assert_eq!(font & all, marks, "{text}");
    }
}

// Catches a link of a page that keeps its rest color under the pointer, in its emphasis or across all of its text
#[test]
fn a_link_of_a_page_lights_in_all_of_its_text_under_the_pointer() {
    let dir = TempDir::create("page-link-hover");
    let mut shell = open_page(&dir, "a.md", "[to *b*](b.md)");
    let mut buffers = FrameBuffers::new();
    let read_colors = |shell: &mut Shell, buffers: &mut FrameBuffers| -> Vec<u32> {
        let frame = buffers.draw(shell);
        let rect = find_text_rect(shell, "to ");
        let glyphs = filter_primitives(&buffers.primitives[..frame.primitive_count], PRIM_KIND_GLYPH_GRAY);
        (glyphs.iter())
            .filter(|glyph| (rect.y as f32..(rect.y + rect.h) as f32).contains(&glyph.pos[1]))
            .map(|glyph| glyph.bg_color)
            .collect()
    };
    let [x, y] = bring_view_element_into_view(&mut shell, &mut buffers, item_id("/link", 1), [1280, 800]);
    let rest = read_colors(&mut shell, &mut buffers);
    move_pointer(&mut shell, &mut buffers, x, y);
    let lit = read_colors(&mut shell, &mut buffers);
    assert_eq!(lit, [lit[0]; 3]);
    assert_ne!(lit, rest);
}

// Catches clicked links opening the wrong page, stale content remaining under a new route, `#fragment` links failing to
// scroll on click or initial load, folder links failing to fall back to `index.md` or `README.md`, and a file of another
// kind formatted as Markdown.
#[test]
fn a_click_opens_the_page_of_a_link_and_a_part_or_a_folder_opens_where_it_points() {
    let dir = TempDir::create("page-click");
    for folder in ["docs", "guide"] {
        fs::create_dir(dir.path.join(folder)).unwrap();
    }
    let filler = "line\n\n".repeat(200);
    fs::write(
        dir.path.join("docs").join("b.md"),
        format!("# B\n\n{filler}## Last part\n\n{filler}"),
    )
    .unwrap();
    fs::write(dir.path.join("docs").join("index.md"), "the index").unwrap();
    fs::write(dir.path.join("guide").join("README.md"), "the readme").unwrap();
    let mut shell = open_page(&dir, "a.md", "[to *b*](docs/b.md#last-part)");
    let mut buffers = FrameBuffers::new();
    let link = item_id("/link", 1);
    click_view_element(&mut shell, &mut buffers, link);
    wait_for_text(&mut shell, &mut buffers, "Last part");
    assert_heading_is_at_the_top(&mut shell, &mut buffers);
    shell.navigate(0, Navigation::Back, 1280, 800);
    wait_for_text(&mut shell, &mut buffers, "to ");

    let mut shell = open_route(&dir, "/docs/b.md#last-part", shell);
    wait_for_text(&mut shell, &mut buffers, "Last part");
    assert_heading_is_at_the_top(&mut shell, &mut buffers);

    let missing = "This file does not exist, or nak cannot open it.";
    for (target, shown, route) in [
        ("/docs", "the index", "/docs/index.md"),
        ("/guide/index.md", missing, "/guide/index.md"),
        ("/guide/#part", "the readme", "/guide/README.md#part"),
        ("/LICENSE", missing, "/LICENSE"),
    ] {
        shell.follow_link_target(0, Ok(target.to_owned()), LinkOpening::Here, 1280, 800);
        wait_for_text(&mut shell, &mut buffers, shown);
        buffers.draw(&mut shell);
        assert_eq!(shell.view(0).guest().map(Guest::address), Some(&document(&dir, route)));
    }
    for folder in ["/docs", "/docs/"] {
        let mut shell = Shell::open_local(|net| View::open_document(&dir.path, folder, net)).unwrap();
        shell.render_opening_frame(1280, 800);
        wait_for_text(&mut shell, &mut buffers, "the index");
    }
    let code = format!("# not a heading\n{}", "x".repeat(400));
    fs::write(dir.path.join("build.py"), &code).unwrap();
    shell.follow_link_target(0, Ok("/build.py".to_owned()), LinkOpening::Here, 1280, 800);
    wait_for_text(&mut shell, &mut buffers, &code);
    assert!(shell.view(0).scrolls_on_axis(item_id("/code", 0), HORIZONTAL));
}

// Catches hard-wrapped paragraphs splitting into extra runs, copied text dropping spaces, or list markers entering copy.
#[test]
fn a_hard_wrapped_paragraph_is_one_run_per_style_and_copies_with_spaces() {
    let dir = TempDir::create("page-wrapped");
    let mut shell = open_page(&dir, "a.md", "one\ntwo **three\nfour** five\nsix");
    assert_eq!(collect_texts(&shell), ["one two ", "three four", " five six"]);
    shell.select_all_text();
    let copied = shell.collect_text_to_copy();
    assert_eq!(copied.as_deref(), Some("one two three four five six"));
    let mut shell = open_page(&dir, "b.md", "one\r\ntwo\r\nthree\r\n");
    shell.select_all_text();
    assert_eq!(shell.collect_text_to_copy().as_deref(), Some("one two three"));
    let mut shell = open_page(&dir, "c.md", "- a\n- [ ] open\n- [x] done\n\n1. b");
    shell.select_all_text();
    assert_eq!(shell.collect_text_to_copy().as_deref(), Some("a\nopen\ndone\nb"));
}

// Catches code blocks wrapping long lines, dropping blank lines on copy, or missing horizontal scroll.
#[test]
fn a_code_block_keeps_its_lines_in_the_box_and_in_a_copy() {
    let dir = TempDir::create("page-code");
    let wide = "\u{3b1}\u{6f22}W\u{1f600}".repeat(60);
    let code = format!(
        "fn main() {{ // https://a.org\n\n\tlet a = \"{}\";\n{wide}\n}}",
        "x".repeat(300)
    );
    let mut shell = open_page(&dir, "a.md", &format!("```\n{code}\n```"));
    shell.select_all_text();
    assert_eq!(shell.collect_text_to_copy().as_ref(), Some(&code));
    let short = open_page(&dir, "b.md", "```\none\n```\n\n```\none\ntwo\n```");
    let [one, two] = ["one", "one\ntwo"].map(|text| find_text_rect(&short, text).h);
    assert_eq!(find_text_rect(&shell, &code).h, one + 4 * (two - one));
    let calculate_room = |shell: &Shell, axis| {
        let id = item_id("/code", 0);
        shell.view(0).calculate_max_scroll(Scrollbar { id, axis })
    };
    assert!(calculate_room(&shell, HORIZONTAL) > 300 * 8 - 1280);
    assert_eq!(calculate_room(&shell, VERTICAL), 0);
    let short_lines = "short\n".repeat(4000);
    let longest = "x".repeat(900);
    let shell = open_page(&dir, "c.md", &format!("```\n{short_lines}{longest}\n{short_lines}```"));
    let solver = shell.view(0).solver();
    let pieces = (0..solver.elements().len()).filter(|&index| solver.element_text(index).contains("short"));
    let mut widths: Vec<i32> = pieces.map(|index| solver.node_rect(index).w).collect();
    widths.sort_unstable();
    let [.., second, widest] = widths[..] else {
        panic!("the code is cut into pieces");
    };
    assert!(second < widest && widest > 900 * 8);
    assert_eq!(calculate_room(&shell, HORIZONTAL), widest - (768 - 2 * 16));
}

// Catches a part of a page without its role or level, a summary that keeps its closed state, and a picture described by
// its path or by the text after it.
#[test]
fn page_parts_carry_roles_states_and_picture_descriptions() {
    let source = "\
## Title *x*

- a

> [b](b.md)

`c`

```
d
```

![first](p.png) ![](q.png) text <img src=r.png alt=last>

<details><summary>more</summary>

body

</details>";
    let mut shell = open_page(&TempDir::create("page-roles"), "a.md", source);
    let solver = shell.view(0).solver();
    let elements = solver.elements();
    let parts: Vec<_> = (0..elements.len())
        .filter(|&at| elements[at].role != ROLE_NONE)
        .collect();
    let roles: Vec<_> = parts.iter().map(|&at| elements[at].role).collect();
    let expected = [
        ROLE_HEADING,
        ROLE_LIST,
        ROLE_LIST_ITEM,
        ROLE_QUOTE,
        ROLE_LINK,
        ROLE_CODE,
        ROLE_CODE,
        ROLE_IMAGE,
        ROLE_IMAGE,
        ROLE_IMAGE,
        ROLE_BUTTON,
    ];
    assert_eq!(roles, expected);
    assert_eq!(elements[parts[0]].dir_level_side, 2 << HEADING_LEVEL_SHIFT);
    assert_eq!(
        [7, 8, 9].map(|part| shell.view(0).read_guest_alt(parts[part])),
        ["first", "", "last"]
    );
    let summary = elements[parts[10]].id;
    let read_state = |shell: &Shell| {
        let view = shell.view(0);
        view.solver().elements()[find_view_element(view, summary)].a11y_flags & (A11Y_EXPANDABLE | A11Y_EXPANDED)
    };
    assert_eq!(read_state(&shell), A11Y_EXPANDABLE);
    let mut buffers = FrameBuffers::new();
    click_view_element(&mut shell, &mut buffers, summary);
    buffers.draw(&mut shell);
    assert_eq!(read_state(&shell), A11Y_EXPANDABLE | A11Y_EXPANDED);
}

// Catches a cell in the wrong column after an empty cell or in a short row, a column without its alignment, a tag that leaves
// its cell, a table that leaves the alignment of its group, and a table in the deepest quote panicking the viewer.
#[test]
fn table_cells_keep_their_columns_sides_and_tags() {
    let dir = TempDir::create("page-table");
    let source = "\
<div align=center>

<details open>

| Left side | Middle side | Right side | No side |
| :--- | :---: | ---: | --- |
| *a* `b` || [go *on*](b.md) | <b>open |
| short | x |
| 1 | 2 | 3 | 4 </details> | 5 |

<i>next</i>

inside

</details>

</div>

outside";
    let shell = open_page(&dir, "a.md", source);
    let rows = collect_table(&shell);
    let texts = rows
        .iter()
        .map(|row| row.iter().map(|(text, _)| text.as_str()).collect::<Vec<_>>());
    let expected = [
        ["Left side", "Middle side", "Right side", "No side"],
        ["a b", "", "go on", "open"],
        ["short", "x", "", ""],
        ["1", "2", "3", "4 "],
    ];
    assert!(texts.eq(expected));
    let solver = shell.view(0).solver();
    let [left, middle, right] = ["1", "2", "3"].map(|text| solver.node_rect(find_run(&shell, text)));
    let [left_cell, middle_cell, right_cell] = [0, 1, 2].map(|column| rows[3][column].1);
    assert!(left.x < left_cell.x + left_cell.w / 4);
    assert!((2 * (middle.x - middle_cell.x) + middle.w - middle_cell.w).abs() <= 2);
    assert!(right.x > right_cell.x + right_cell.w * 3 / 4);
    let is_bold = |text: &str| solver.elements()[find_run(&shell, text)].font_size & FONT_BOLD != 0;
    assert_eq!(["open", "short"].map(is_bold), [true, false]);
    assert!(find_text_rect(&shell, "inside").x > find_text_rect(&shell, "outside").x);

    let table = solver
        .elements()
        .iter()
        .position(|element| element.role == ROLE_TABLE)
        .unwrap();
    let table_box = solver.node_rect(solver.elements()[table].parent_index as usize);
    let table = solver.node_rect(table);
    assert!((2 * (table.x - table_box.x) + table.w - table_box.w).abs() <= 1 && table.w < table_box.w);

    let quotes = "> ".repeat(16);
    let deep = format!("{quotes}| a |\n{quotes}| - |\n{quotes}| [![p](p.png)](b.md) end |");
    assert_eq!(draw_page("page-deep-table", "a.md", &deep), ["a", " end"]);
}

// Catches tabs missing the title extracted from the first heading (including headings with inline marks).
#[test]
fn a_tab_takes_its_title_from_the_first_heading_once_its_page_shows() {
    let dir = TempDir::create("page-title");
    fs::write(dir.path.join("b.md"), "text\n\n# The *title* `of` it\n\n# Another").unwrap();
    let mut shell = open_page(&dir, "a.md", "start");
    assert_eq!(shell.view(0).format_title(), "a.md");
    shell.follow_link_target(0, Ok("/b.md".to_owned()), LinkOpening::BackgroundTab, 1280, 800);
    assert_eq!(shell.tabs[1].views[0].format_title(), "b.md");
    let tab = item_id(TAB_ID_NAME, shell.tabs[1].serial);
    shell.apply_shell_action(tab, 1280, 800);
    wait_for_text(&mut shell, &mut FrameBuffers::new(), "Another");
    assert_eq!(shell.view(0).format_title(), "The title of it");
    for (name, source, title) in [
        ("c.md", "![logo](a.png) ![b](b.png)\n===\n\n# Named", "Named"),
        ("d.md", "![logo](a.png) Two\\\nlines\n===", "Two lines"),
        ("e.md", "# ![logo](a.png)\n\ntext", "e.md"),
    ] {
        assert_eq!(open_page(&dir, name, source).view(0).format_title(), title);
    }
}

// Catches pages past the fuel weight limit crashing the viewer or rendering plain text without the notice, and a split
// chunk of a Windows file ending in a lone `\r`.
#[test]
fn a_page_past_the_limit_shows_as_plain_text_with_the_reason() {
    for line_end in ["\n", "\r\n"] {
        let source = format!("# first line\n{}", "- a\n".repeat(200_000)).replace('\n', line_end);
        let texts = draw_page("page-large", "a.md", &source);
        assert_eq!(texts[0], TOO_LARGE);
        assert!(texts[1].starts_with(&format!("# first line{line_end}- a{line_end}")));
        assert!(texts.len() > 10 && texts.iter().all(|text| !text.ends_with(['\r', '\n'])));
    }
}

// Catches empty blocks at the end of a page panicking the viewer, or preceding text being read twice.
#[test]
fn a_page_that_ends_in_an_empty_block_draws_the_text_before_it() {
    let dir = TempDir::create("page-empty");
    let blocks = [
        "#",
        "> #",
        "- #",
        "[](../../up.md)",
        "![](../../up.png)",
        "![](//example.org/x.png)",
        "[![](../../up.png)](../../up.md)",
        ">",
        "-",
        "1.",
        "- [ ] ",
        "```\n```",
    ];
    for block in blocks {
        for source in [format!("text\n\n{block}"), format!("{block}\n\ntext")] {
            let shell = open_page(&dir, "a.md", &source);
            assert!(shell.view(0).build_banner().is_none(), "{source:?}");
            let count = collect_texts(&shell).iter().filter(|text| *text == "text").count();
            assert_eq!(count, 1, "{source:?}");
        }
    }
}

// Catches multi-digit list numbers colliding with item text, and markers floating above the first line.
#[test]
fn the_marks_of_a_list_stand_before_the_first_line_of_their_items() {
    let source = "100. c\n101. d\n\ntext\n\n1. # High";
    let dir = TempDir::create("page-list");
    let mut shell = open_page(&dir, "a.md", source);
    let mut buffers = FrameBuffers::new();
    let frame = buffers.draw(&mut shell);
    let glyphs = filter_primitives(&buffers.primitives[..frame.primitive_count], PRIM_KIND_GLYPH_GRAY);
    let row = |text: &str| {
        let rect = find_text_rect(&shell, text);
        let lines = rect.y as f32..(rect.y + rect.h) as f32;
        let mut row: Vec<_> = glyphs.iter().filter(|glyph| lines.contains(&glyph.pos[1])).collect();
        row.sort_by(|a, b| a.pos[0].total_cmp(&b.pos[0]));
        row
    };
    let long_number = row("c");
    assert_eq!(long_number.len(), 5);
    let [dot, letter] = [long_number[3], long_number[4]];
    assert!(letter.pos[0] - (dot.pos[0] + dot.size[0]) > 3.0);
    let high = row("High");
    assert_eq!(high.len(), 6);
    let [digit_end, letter_end] = [high[0], high[2]].map(|glyph| glyph.pos[1] + glyph.size[1]);
    assert!((digit_end - letter_end).abs() <= 1.0, "{digit_end} {letter_end}");
}

// Catches unbounded nesting or unclosed syntax breaking the viewer or dropping text.
#[test]
fn a_page_of_endless_nesting_or_open_marks_draws_its_text() {
    let nested: String = (0..300)
        .map(|depth| format!("{}- item{depth}\n", "  ".repeat(depth)))
        .collect();
    for (name, source, shown) in [
        ("quotes", format!("{}deep", ">".repeat(100_000)), "deep"),
        (
            "quoted lists",
            format!("> {}", nested.trim_end().replace('\n', "\n> ")),
            "item299",
        ),
        ("lists", nested, "item299"),
        ("brackets", format!("{}open", "[".repeat(100_000)), "open"),
        ("fence", "```\nfn main() {".to_owned(), "fn main() {"),
    ] {
        let texts = draw_page(&format!("page-nested-{name}"), "a.md", &source);
        assert!(texts.concat().ends_with(shown), "{name}");
    }
}

// Catches pages admitted by byte weights that exceed first-frame fuel, hot-frame throttle, or arena memory limits.
#[test]
fn the_heaviest_pages_that_the_weights_let_through_stay_inside_every_limit() {
    for name in [
        "links",
        "wide table",
        "code",
        "nested lists",
        "numbers",
        "rules in items",
        "old line ends",
        "quote marks",
        "headings",
        "addresses in angles",
        "bare www",
        "entities",
        "pictures",
        "picture tags",
        "link tags",
        "open tags",
    ] {
        let (_, unit) = PAGE_UNITS.iter().find(|(known, _)| *known == name).unwrap();
        let cost = measure_page(&build_largest_page(unit));
        assert!(cost.first_frame <= MAX_FIRST_FRAME, "{name} {cost:?}");
        assert!(cost.later_frame < HOT_FRAME_INSTRUCTIONS, "{name} {cost:?}");
        assert!(cost.arena_bytes < PAGE_ARENA_BYTES, "{name} {cost:?}");
    }
}

// Catches a large page parsing on the main thread, or a small page waiting on a worker.
#[test]
#[cfg(target_arch = "x86_64")]
fn a_large_page_parses_on_a_worker() {
    let dir = TempDir::create("page-worker");
    for (words, workers) in [(1_000, 0), (60_000, 1)] {
        let shell = open_page(&dir, "a.md", &"word ".repeat(words));
        assert_eq!(shell.workers.count_workers(), workers, "{words}");
    }
}

// Catches page allocations leaking across navigations instead of resetting the arena.
#[test]
fn pages_that_open_one_after_another_take_the_memory_of_one() {
    let dir = TempDir::create("page-memory");
    let source = "~~a~~ ".repeat(10_000);
    let mut shell = open_page(&dir, "a.md", &format!("{source}\n\nend a"));
    fs::write(dir.path.join("b.md"), format!("{source}\n\nend b")).unwrap();
    let taken = measure_arena(&shell);
    let mut buffers = FrameBuffers::new();
    for name in ["b", "a", "b"] {
        shell.follow_link_target(0, Ok(format!("/{name}.md")), LinkOpening::Here, 1280, 800);
        wait_for_text(&mut shell, &mut buffers, &format!("end {name}"));
    }
    assert_eq!(measure_arena(&shell), taken);
}

// Benchmark helper used to fit viewer byte weights across `PAGE_UNITS` and `.md` files in `NAK_VIEWER_PAGES`.
#[test]
#[ignore]
fn measure_viewer_pages() {
    println!("page | bytes | first frame | later frame | arena bytes");
    let units = PAGE_UNITS
        .iter()
        .map(|(name, unit)| ((*name).to_owned(), build_largest_page(unit)));
    let files = (std::env::var_os("NAK_VIEWER_PAGES").into_iter())
        .flat_map(|folder| fs::read_dir(folder).unwrap())
        .map(|entry| entry.unwrap().path())
        .map(|path| (path.display().to_string(), fs::read_to_string(path).unwrap()));
    for (name, source) in units.chain(files) {
        let PageCost {
            first_frame,
            later_frame,
            arena_bytes,
        } = measure_page(&source);
        println!(
            "{name} | {} | {first_frame} | {later_frame} | {arena_bytes}",
            source.len()
        );
    }
}

#[derive(Debug)]
struct PageCost {
    first_frame: u32,
    later_frame: u32,
    arena_bytes: usize,
}

// Appends trailing text so the harness can detect completion once more than the three wrapper boxes are emitted.
pub(super) fn build_largest_page(unit: &str) -> String {
    let build = |count: usize| format!("{}\n\nend", unit.repeat(count));
    let fits = |count: usize| weights::fits_fuel(&build(count), weights::LIMIT);
    let mut count = 1;
    while count * unit.len() < FILE_BLOCK_BYTES / 8 && fits(count * 2) {
        count *= 2;
    }
    let mut step = count / 2;
    while step > 0 {
        if fits(count + step) {
            count += step;
        }
        step /= 2;
    }
    build(count)
}

fn measure_page(source: &str) -> PageCost {
    let dir = TempDir::create("page-cost");
    let path = dir.path.join("a.md");
    fs::write(&path, source).unwrap();
    let mut shell = open_document(&path);
    let mut buffers = FrameBuffers::new();
    let mut read_costliest = |shell: &mut Shell, flag: u32| {
        let mut costliest = 0;
        let give_up = Instant::now() + LOAD_WAIT;
        loop {
            shell.apply_loads(1280, 800);
            shell.receive_worker_replies();
            buffers.draw(shell);
            costliest = costliest.max(shell.devtools.timings.guest_instructions);
            let view = shell.view(0);
            let banner = view.build_banner().map(|banner| banner.text);
            assert!(banner.is_none(), "{banner:?} {:?}", source.get(..20));
            let context = view.read_guest_frame_context();
            if context.input_flags & flag == flag && context.element_count > 3 {
                return costliest;
            }
            assert!(Instant::now() < give_up, "the page draws");
            thread::sleep(LOAD_POLL_WAIT);
        }
    };
    let first_frame = read_costliest(&mut shell, 0);
    shell.follow_link_target(0, Ok("#part".to_owned()), LinkOpening::Here, 1280, 800);
    shell.devtools.timings.guest_instructions = 0;
    let later_frame = read_costliest(&mut shell, FRAME_INPUT_ROUTE_CHANGED);
    PageCost {
        first_frame,
        later_frame,
        arena_bytes: measure_arena(&shell),
    }
}

// The page arena sits first in the App Heap. Since fresh heap memory is zeroed, its highest non-zero byte marks the
// high-water usage.
pub(super) fn measure_arena(shell: &Shell) -> usize {
    let heap = shell.view(0).read_guest_heap();
    let arena = &heap[..PAGE_ARENA_BYTES];
    arena.iter().rposition(|&byte| byte != 0).map_or(0, |last| last + 1)
}

pub(super) fn open_page(dir: &TempDir, name: &str, source: &str) -> Shell {
    let path = dir.path.join(name);
    fs::write(&path, source).unwrap();
    let mut shell = open_document(&path);
    wait_until(&mut shell, &mut FrameBuffers::new(), 0, "the page", |text| {
        !text.is_empty()
    });
    shell
}

pub(super) fn open_route(dir: &TempDir, route: &str, shell: Shell) -> Shell {
    drop(shell);
    let mut shell = Shell::open_local(|net| View::open_document(&dir.path, route, net)).unwrap();
    shell.render_opening_frame(1280, 800);
    assert_eq!(shell.view(0).guest().map(Guest::address), Some(&document(dir, route)));
    shell
}

pub(super) fn draw_page(dir_name: &str, name: &str, source: &str) -> Vec<String> {
    collect_texts(&open_page(&TempDir::create(dir_name), name, source))
}

pub(super) fn collect_texts(shell: &Shell) -> Vec<String> {
    let solver = shell.view(0).solver();
    (0..solver.elements().len())
        .map(|index| solver.element_text(index).to_owned())
        .filter(|text| !text.is_empty())
        .collect()
}

fn assert_heading_is_at_the_top(shell: &mut Shell, buffers: &mut FrameBuffers) {
    buffers.draw(shell);
    let top = shell.body_rect.min_y;
    let view = shell.view(0);
    let y = view.solver().node_rect(find_view_element(view, id("last-part"))).y;
    assert!((top..top + 40).contains(&y), "{y}");
}

fn collect_table(shell: &Shell) -> Vec<Vec<(String, NodeRect)>> {
    let solver = shell.view(0).solver();
    let elements = solver.elements();
    let children =
        |parent: usize| (parent + 1..elements.len()).filter(move |&at| elements[at].parent_index as usize == parent);
    let read_text = |cell: usize| {
        let end = (cell + 1..elements.len()).find(|&at| (elements[at].parent_index as usize) < cell);
        (cell..end.unwrap_or(elements.len()))
            .map(|at| solver.element_text(at))
            .collect()
    };
    let table = elements.iter().position(|element| element.role == ROLE_TABLE).unwrap();
    children(table)
        .map(|row| {
            children(row)
                .map(|cell| (read_text(cell), solver.node_rect(cell)))
                .collect()
        })
        .collect()
}

fn find_run(shell: &Shell, text: &str) -> usize {
    let solver = shell.view(0).solver();
    let found = (0..solver.elements().len()).find(|&index| solver.element_text(index) == text);
    found.expect("the page holds the text")
}

pub(super) fn find_text_rect(shell: &Shell, text: &str) -> NodeRect {
    let solver = shell.view(0).solver();
    let elements = solver.elements();
    let run = find_run(shell, text);
    let parent = elements[run].parent_index as usize;
    let is_in_paragraph = elements[parent].layout_flags & CONTAINER_MODE_MASK == CONTAINER_PARAGRAPH;
    solver.node_rect(if is_in_paragraph { parent } else { run })
}
