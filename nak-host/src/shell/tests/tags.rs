use nak_abi::element::{FONT_BOLD, FONT_ITALIC, FONT_MONO, LEAF_KIND_SHIFT, LEAF_PIXELS};
use nak_abi::frame::FRAME_INPUT_ROUTE_CHANGED;

use super::documents::wait_for_text;
use super::pages::{collect_texts, draw_page, find_text_rect, open_page, open_route};
use super::*;

const CHEVRON_DOWN: &str = "\u{E010}";
const CHEVRON_RIGHT: &str = "\u{E00F}";

// Catches tags leaking into text, undecoded entities, uncollapsed whitespace, comments or unknown tags dropping text,
// and unclosed tags hiding following text.
#[test]
fn html_tags_strip_cleanly_while_preserving_text() {
    let rows: [(&str, &[&str]); 32] = [
        (
            "<p>a <strong>b</strong>\n  <em>c</em> &amp;&nbsp;&#65;&#x42; &nope;</p>",
            &["a ", "b", " ", "c", " &\u{A0}AB &nope;"],
        ),
        ("x <B>y</B> <i\nclass=z>w</i>", &["x ", "y", " ", "w"]),
        ("<DIV\n  align='center'\n>a</DIV>", &["a"]),
        ("<p>a<br>  b<br/></p>", &["a\nb"]),
        ("a<br>\n  b<br>", &["a\nb"]),
        ("<!-- one\n\ntwo -->\n\na <!-- b --> c", &["a  c"]),
        ("<!-- no end\n\na", &[]),
        ("<section>a <mark>b</mark></section>", &["a b"]),
        ("<p>a < b <c", &["a < b <c"]),
        ("<p>a < b > c</p>", &["a < b > c"]),
        ("<p>a <!-- b --> c</p>", &["a c"]),
        ("a<br> b", &["a\nb"]),
        ("[a</a> b](b.md)", &["a b"]),
        ("a <b unclosed", &["a <b unclosed"]),
        ("<p title=\"a > b\">c</p>", &["c"]),
        ("<table><tr>\n<td>a</td>\n<td>b</td></tr></table>", &["a b"]),
        (
            "<table><tr><td>a</td><td>b</td></tr><tr><td>c</td></tr></table>",
            &["a b", "c"],
        ),
        ("<ul><li>a</li><li>b</li></ul>c", &["\u{2022} a", "\u{2022} b", "c"]),
        (
            "<ol>\n<li><p>a</p>\n<li><h3>b</h3>c</ol>",
            &["\u{2022} a", "b", "\u{2022} c"],
        ),
        ("<blockquote>a</blockquote>b", &["a", "b"]),
        ("<pre>\na  &lt;b>\n\n  <i>c</i><br><p>d\n</pre>", &["a  <b>\n\n  c\nd"]),
        (
            "<style>\na < b {}\n\nc\n</style>\n\n<script>x = '</b>'</script >d",
            &["d"],
        ),
        ("<SCRIPT>a < b</SCRIPT>c", &["c"]),
        ("<script>a", &[]),
        ("<p>a<!-->b<!--->c</p>", &["abc"]),
        ("<p>a</img src=https://a.org/x alt=b></p>", &["a"]),
        (
            "<li><details open><summary>a</summary>b</details>",
            &[CHEVRON_DOWN, "a", "b"],
        ),
        ("# a<br>", &["a"]),
        ("<b>a <b>b</b> c</b>", &["a b c"]),
        ("<b>a\n\nb", &["a", "b"]),
        ("<hr>\n\na", &["a"]),
        ("- <b>a\n  - b", &["\u{2022}", "a", "\u{2022}", "b"]),
    ];
    for (source, expected) in rows {
        let texts = draw_page("tags-text", "a.md", &format!("start\n\n{source}"));
        assert_eq!(texts[1..], *expected, "{source:?}");
    }
}

// Catches inline tag marks failing to style their text or leaking past their closing tag or paragraph.
#[test]
fn inline_tag_marks_apply_to_their_text_and_end_at_block_boundaries() {
    let source = "<b>bold</b> <code>code</code> x<sup>small</sup> **a <b>b</b> c** <i>open\n\nplain";
    let shell = open_page(&TempDir::create("tags-marks"), "a.md", source);
    let solver = shell.view(0).solver();
    let read_font = |text: &str| {
        let found = (0..solver.elements().len()).find(|&index| solver.element_text(index) == text);
        solver.elements()[found.unwrap()].font_size
    };
    let marks = FONT_BOLD | FONT_ITALIC | FONT_MONO;
    for (text, expected) in [
        ("bold", FONT_BOLD),
        ("code", FONT_MONO),
        ("small", 0),
        ("a b c", FONT_BOLD),
        ("open", FONT_ITALIC),
        ("plain", 0),
    ] {
        assert_eq!(read_font(text) & marks, expected, "{text}");
    }
    assert!(read_font("small") < read_font("plain"));
    let source = "<details><summary>first\n\n<b>\nbold\n\n<span>\nstill bold";
    let shell = open_page(&TempDir::create("tags-summary-marks"), "a.md", source);
    assert_eq!(collect_bold_texts(&shell), ["bold "]);
    assert_eq!(
        collect_texts(&shell).concat(),
        format!("{CHEVRON_RIGHT}first bold still bold")
    );
}

// Catches HTML links losing their target or text, leaking past their paragraph, or conflicting with Markdown links.
#[test]
fn html_links_resolve_targets_and_end_with_their_paragraph() {
    let rows: [(&str, &[&str], &str); 11] = [
        (
            "<a href=\"b.md?x=1&amp;y=2\">a <b>b</b></a> c",
            &["/b.md?x=1&y=2"],
            "a b c",
        ),
        ("<a href=b.md>a\n\nb", &["/b.md"], "ab"),
        ("- <a href=b.md>a\n- b", &["/b.md"], "\u{2022}a\u{2022}b"),
        (
            "<a href=b.md>[a](c.md) ![b](https://a.org/b.svg)</a> [d](e.md)",
            &["/b.md", "/e.md"],
            "a b d",
        ),
        ("[a <a href=c.md>b</a> c](b.md) d", &["/b.md"], "a b c d"),
        (
            "- <a href=b.md>a\n  - b\n  - c",
            &["/b.md"],
            "\u{2022}a\u{2022}b\u{2022}c",
        ),
        (
            "<p><a href=\"b.md\"><img src=\"https://a.org/x.svg\" alt=\"c\"></a></p>",
            &["/b.md"],
            "c",
        ),
        ("<a href=\" b.md\n\">a</a>", &["/b.md"], "a"),
        (
            "<p><a href=https://example.com/?a=1&b='2>click</a></p>\n\nnext",
            &["https://example.com/?a=1&b='2"],
            "clicknext",
        ),
        ("<img src=' https://a.org/x ' alt=c>", &["https://a.org/x"], "c"),
        ("a</a> <a name=x>b</a> [c](d.md)", &["/d.md"], "a b c"),
    ];
    for (source, expected, text) in rows {
        let shell = open_page(&TempDir::create("tags-links"), "a.md", source);
        let solver = shell.view(0).solver();
        let targets: Vec<&str> = (0..solver.elements().len())
            .filter_map(|index| solver.find_link(index))
            .map(Result::unwrap)
            .collect();
        assert_eq!(targets, expected, "{source:?}");
        assert_eq!(collect_texts(&shell).concat(), text, "{source:?}");
    }
}

// Catches aligned groups closing early on inner tags, aligning lists or trailing blocks, or leaking past their list
// item.
#[test]
fn aligned_groups_align_contained_blocks_without_leaking() {
    let pages = [
        (
            "<div align=\"center\">\n\nin one\n\n<div>\n\nin two\n\n</div>\n\n# in title\n\n- item one\n\nin three</div>\n\n\
             out one\n\n<p align=\"center\">in four</p>\n\nout two\n\n<h3 align=center>in five</h3>\n\n\
             <p align=center>\n\nout three\n\n- item two\n\n  <div align=center>\n\n  in item\n\n- </div> item three\n\nout four",
            14,
        ),
        (
            "out one\n\n<div align=center>\n\n<details open><summary>item one</summary>\n\nin body\n\n</details>\n\n</div>",
            3,
        ),
        (
            "<div align=center>\n\n- item one</div>\n  - item two\n\n<b>in one</b>\n\nin two\n\n## in title</div>\n\nout one\n\n\
             <div align=center>\n\n<p align=left>out two</p>\n\n</div>\n\n\
             <p align='right'>right one</p>\n\n<h3 align=RIGHT>right title</h3>\n\n\
             <div align=right>\n\nright two\n\n- item three\n\n<p align=center>in three</p>\n\n</div>\n\n\
             <p align=center>in four\n<h3>out three</h3>\nout four</p>",
            15,
        ),
        (
            "<div align=center>\n\nin hello <div>world</div>\n\nin after\n\n> in quote\n\n</div>\n\nout one\n\n\
             <div align=center>\n<details open>\n<summary>item more</summary>\n<div>\nin details\n</details>\n\
             in still\n</div>\nout two",
            8,
        ),
        (
            "out one\n\n- <!-- --> <div align=\"center\">\n  inside</div>\n  # item title",
            2,
        ),
    ];
    for (source, count) in pages {
        let mut shell = open_page(&TempDir::create("tags-group"), "a.md", source);
        let texts = collect_texts(&shell);
        let texts = texts.iter().filter(|text| text.contains(' '));
        assert_eq!(texts.clone().count(), count);
        let column = find_text_rect(&shell, "out one");
        let column_end = column.x + column.w;
        for text in texts {
            let line = measure_line(&mut shell, text);
            let rect = match text.as_str() {
                "in item" | "in body" | "in quote" | "in details" => find_text_rect(&shell, text),
                _ => column,
            };
            let from_middle = line[0] + line[1] - 2 * rect.x - rect.w;
            match text.split(' ').next() {
                Some("in") => assert!(from_middle.abs() <= 4, "{text} {line:?}"),
                Some("right") => assert!(line[1] >= column_end - 4, "{text} {line:?}"),
                Some("out") => assert!(line[0] <= column.x + 4, "{text} {line:?}"),
                _ => assert!(line[1] < column.x + column.w / 2, "{text} {line:?}"),
            }
        }
    }
}

// Catches image size attributes being dropped, applied to the wrong axis, or distorting aspect ratio.
#[test]
fn picture_tags_respect_size_attributes_and_preserve_aspect_ratio() {
    let dir = TempDir::create("tags-pictures");
    let mut encoder = png::Encoder::new(File::create(dir.path.join("p.png")).unwrap(), 40, 20);
    encoder.set_color(png::ColorType::Rgb);
    let mut writer = encoder.write_header().unwrap();
    writer.write_image_data(&[7; 40 * 20 * 3]).unwrap();
    writer.finish().unwrap();
    let width = find_text_rect(&open_page(&dir, "a.md", "end"), "end").w;
    let rows = [
        ("", [40, 20]),
        ("width=\"100\"", [100, 50]),
        ("width='60px' height=60", [60, 30]),
        ("height=10", [20, 10]),
        ("height=60", [40, 20]),
        ("width=50%", [width / 2, width / 4]),
        ("width=0 height=10", [20, 10]),
        ("width=5000", [width, width / 2]),
        ("width=12.5%", [width * 12 / 100, width * 6 / 100]),
    ];
    let pages = rows.map(|(size, expected)| (format!("<img src=p.png {size}>\n\nend"), expected));
    let cell = ("| a |\n| - |\n| <img src=p.png width=100%> |".to_owned(), [40, 20]);
    for (source, expected) in pages.into_iter().chain([cell]) {
        let mut shell = open_page(&dir, "a.md", &source);
        let give_up = Instant::now() + LOAD_WAIT;
        let mut buffers = FrameBuffers::new();
        loop {
            shell.apply_loads(1280, 800);
            shell.receive_worker_replies();
            buffers.draw(&mut shell);
            let solver = shell.view(0).solver();
            let pictures = (0..solver.elements().len())
                .filter(|&at| solver.elements()[at].layout_flags & LEAF_KIND_MASK == LEAF_PIXELS << LEAF_KIND_SHIFT);
            let sizes: Vec<_> = pictures
                .map(|at| solver.node_rect(at))
                .map(|rect| [rect.w, rect.h])
                .collect();
            if sizes == [expected] {
                break;
            }
            assert!(Instant::now() < give_up, "{source:?} gives {sizes:?}");
            thread::sleep(LOAD_POLL_WAIT);
        }
    }
}

// Catches inline tags entering a heading's id or tab title, and old `<a name>` / `id` anchors failing to scroll to
// their heading.
#[test]
fn inline_tags_stay_out_of_heading_ids_and_old_anchors_scroll_to_headings() {
    let dir = TempDir::create("tags-headings");
    let filler = "line\n\n".repeat(60);
    let source = format!(
        "# <img src=\"https://a.org/logo.svg\" alt=\"logo\"> The <code>title</code>\n\n{filler}\
         ## <a name=\"inside\"></a> Title\n\n{filler}<a id='above'></a>\n### Second\n\n{filler}\
         <h2 id=\"own\">Third &amp; last</h2>\n\n{filler}<a name=lost></a>\n\ntext\n\n# Fourth\n\n\
         <a name=gone></a>\n<hr>\n\n# Fifth\n\n{filler}<a name=\"\" id=both></a>\n# Sixth\n\n{filler}"
    );
    let shell = open_page(&dir, "a.md", &source);
    assert_eq!(shell.view(0).format_title(), "The title");
    let texts = collect_texts(&shell);
    for heading in ["Title", "Second", "Third & last", "Fourth"] {
        assert!(texts.iter().any(|text| text == heading), "{heading}");
    }
    let has_id = |id: u64| shell.view(0).solver().elements().iter().any(|element| element.id == id);
    assert!(has_id(id("-title")) && has_id(id("third--last")) && !has_id(id("lost")) && !has_id(id("gone")));
    let mut shell = shell;
    for (part, heading) in [
        ("inside", "Title"),
        ("above", "Second"),
        ("own", "Third & last"),
        ("both", "Sixth"),
    ] {
        shell = open_route(&dir, &format!("/a.md#{part}"), shell);
        wait_for_text(&mut shell, &mut FrameBuffers::new(), heading);
        FrameBuffers::new().draw(&mut shell);
        let y = find_text_rect(&shell, heading).y - shell.body_rect.min_y;
        assert!((0..40).contains(&y), "{part} {y}");
    }
}

// Catches closed `<details>` showing their body, clicks failing to toggle, state lost across navigation or file edits,
// and duplicate summaries toggling together.
#[test]
fn details_toggles_on_click_and_persists_across_navigation_and_edits() {
    let dir = TempDir::create("tags-details");
    let body = "<details><summary>More <b>here</b></summary>\n\none\n\n</details>\n\n\
        <details open>\n<summary>More <b>here</b></summary>\n\ntwo\n\n</details>\n\n\
        <details>\n\nthree\n\n</details>\n\nend [b](b.md)";
    fs::write(dir.path.join("b.md"), "other").unwrap();
    let mut shell = open_page(&dir, "a.md", body);
    let mut buffers = FrameBuffers::new();
    let keys = ["More here", "More here-1", ""].map(|name| id(&format!("/a.md/details/{name}")));
    let shows = |shell: &Shell| ["one", "two", "three"].map(|text| has_view_text(shell.view(0), text));
    assert_eq!(shows(&shell), [false, true, false]);
    assert!(has_view_text(shell.view(0), "Details"));
    click_view_element(&mut shell, &mut buffers, keys[0]);
    wait_for_text(&mut shell, &mut buffers, "one");
    click_view_element(&mut shell, &mut buffers, keys[2]);
    wait_for_text(&mut shell, &mut buffers, "three");
    click_view_element(&mut shell, &mut buffers, keys[1]);
    buffers.draw(&mut shell);
    buffers.draw(&mut shell);
    assert_eq!(shows(&shell), [true, false, true]);

    fs::write(dir.path.join("a.md"), format!("new line\n\n{body}")).unwrap();
    shell.follow_link_target(0, Ok("/b.md".to_owned()), LinkOpening::Here, 1280, 800);
    wait_for_text(&mut shell, &mut buffers, "other");
    shell.navigate(0, Navigation::Back, 1280, 800);
    wait_for_text(&mut shell, &mut buffers, "new line");
    assert_eq!(shows(&shell), [true, false, true]);
    shell.view_mut(0).set_keyboard_focus(keys[0]);
    for is_shown in [false, true, false] {
        assert!(shell.press_keyboard_focus(1280, 800));
        buffers.draw(&mut shell);
        buffers.draw(&mut shell);
        assert_eq!(shows(&shell), [is_shown, false, true]);
    }
}

// Catches `#fragment` targets inside closed `<details>` failing to expand and scroll on initial load or link clicks,
// re-clicking a `#fragment` closing an already open `<details>`, and a `#fragment` that arrives in a hidden tab lost.
#[test]
fn fragment_inside_closed_details_opens_enclosing_sections() {
    let dir = TempDir::create("tags-way");
    let filler = "line\n\n".repeat(60);
    let source = format!(
        "start [go](#deep-1)\n\n{filler}<details><summary>other</summary>\n\nhidden\n\n</details>\n\n## After\n\n\
         <details><summary>outer</summary>\n\n<details><summary>inner</summary>\n\n\
         ## Deep 1\n\n</details>\n\n</details>\n\n{filler}"
    );
    let assert_shown = |shell: &mut Shell| {
        wait_for_text(shell, &mut FrameBuffers::new(), "Deep 1");
        FrameBuffers::new().draw(shell);
        let y = find_text_rect(shell, "Deep 1").y - shell.body_rect.min_y;
        assert!((0..40).contains(&y), "{y}");
        assert!(!has_view_text(shell.view(0), "hidden"));
    };
    let mut shell = open_page(&dir, "a.md", &source);
    assert!(!has_view_text(shell.view(0), "inner"));
    for _ in 0..2 {
        shell.follow_link_target(0, Ok("#deep-1".to_owned()), LinkOpening::Here, 1280, 800);
        assert_shown(&mut shell);
    }
    fs::write(dir.path.join("b.md"), "other page").unwrap();
    let mut shell = open_route(&dir, "/b.md", shell);
    wait_for_text(&mut shell, &mut FrameBuffers::new(), "other page");
    shell.follow_link_target(0, Ok("/a.md#after".to_owned()), LinkOpening::Here, 1280, 800);
    wait_for_text(&mut shell, &mut FrameBuffers::new(), "After");
    FrameBuffers::new().draw(&mut shell);
    assert!(!has_view_text(shell.view(0), "hidden") && !has_view_text(shell.view(0), "inner"));
    shell.navigate(0, Navigation::Back, 1280, 800);
    wait_for_text(&mut shell, &mut FrameBuffers::new(), "other page");
    shell.follow_link_target(0, Ok("/a.md#deep-1".to_owned()), LinkOpening::Here, 1280, 800);
    assert_shown(&mut shell);
    let mut shell = open_route(&dir, "/a.md#deep-1", shell);
    assert_shown(&mut shell);
    let mut buffers = FrameBuffers::new();
    click_view_element(&mut shell, &mut buffers, id("/a.md/details/inner"));
    buffers.draw(&mut shell);
    buffers.draw(&mut shell);
    assert!(!has_view_text(shell.view(0), "Deep 1"));
    shell.follow_link_target(0, Ok("#deep-1".to_owned()), LinkOpening::Here, 1280, 800);
    assert_shown(&mut shell);

    let mut shell = open_page(&dir, "a.md", &source);
    shell.follow_link_target(0, Ok("#deep-1".to_owned()), LinkOpening::Here, 1280, 800);
    shell.apply_shell_action(NEW_TAB, 1280, 800);
    buffers.draw(&mut shell);
    wait_for_arrivals(&mut shell);
    let flags = shell.tabs[0].views[0].read_guest_frame_context().input_flags;
    assert_eq!(flags, FRAME_INPUT_HIDDEN | FRAME_INPUT_ROUTE_CHANGED);
    let first_tab = item_id(TAB_ID_NAME, shell.tabs[0].serial);
    shell.apply_shell_action(first_tab, 1280, 800);
    assert_shown(&mut shell);

    let source = "See <a id=\"api\" href=\"#api\">this</a>\n\n<details><summary>one</summary>\n\n## API\n\n</details>\n\n\
        <details><summary>two</summary>\n\n## <a name=\"old part\"></a> Second\n\n</details>";
    for (part, shown) in [("api", [true, false]), ("old%20part", [false, true])] {
        let mut shell = open_page(&dir, "c.md", source);
        shell.follow_link_target(0, Ok(format!("#{part}")), LinkOpening::Here, 1280, 800);
        let heading = if shown[0] { "API" } else { "Second" };
        wait_for_text(&mut shell, &mut FrameBuffers::new(), heading);
        let is_shown = ["API", "Second"].map(|text| has_view_text(shell.view(0), text));
        assert_eq!(is_shown, shown, "{part}");
    }
}

// Catches Markdown summaries leaking into the hidden body or absorbing following lists or blocks.
#[test]
fn summary_absorbs_paragraphs_until_closing_tag_or_non_paragraph() {
    for (source, expected) in [
        (
            "<details>\n<summary>\n\n**Bold** title\n\n</summary>\n\nbody\n\n</details>\n\nend",
            "Bold titleend",
        ),
        (
            "<details><summary>\n\none\n\ntwo\n\n- body\n\n</details>\n\nend",
            "one twoend",
        ),
        ("<details><summary>one\n\ntwo</details>\n\nend", "one twoend"),
        (
            "<details>\n<summary>\n\n**one**</summary>\n\nbody\n\n</details>\n\nend",
            "oneend",
        ),
        (
            "<details><summary>\n\none<br>\n\ntwo <div>x</div>\n\n</summary>body</details>\n\nend",
            "one two xend",
        ),
        (
            "<details><summary>one</summary>\n\n<div align=\"center\">\n\n<details><summary>in</summary>\n\n\
             two </details></div>\n\nbody\n</details>\n\nend",
            "oneend",
        ),
        ("> <details><summary>\n>\n> one\n\nend", "oneend"),
        (
            "<details><summary>\n\n</summary>\n\nbody\n\n</details>\n\nend",
            "Detailsend",
        ),
        (
            "<details><summary><h3>one</h3><p>two</p></summary>body</details>end",
            "one twoend",
        ),
    ] {
        let texts = draw_page("tags-summary", "a.md", source);
        assert_eq!(texts.concat(), format!("{CHEVRON_RIGHT}{expected}"), "{source:?}");
    }
}

// Catches unclosed tags past the depth cap styling the next item or closing an outer group, and deeply nested or unclosed
// tags dropping page text or crashing the viewer.
#[test]
fn deep_and_unclosed_tags_keep_the_page_text_and_do_not_leak() {
    let dir = TempDir::create("tags-deep");
    let groups = "<div align=center>".repeat(16);
    let shell = open_page(&dir, "a.md", &format!("{groups}\n\n- x <a href=z.md><b>bold\n- plain"));
    assert_eq!(collect_bold_texts(&shell), ["bold"]);
    let groups = format!("{}<div align=center>", "<details open>".repeat(15));
    for skipped in ["- x </div>", "> x </div>"] {
        let source = format!("{groups}\n\n{skipped}\n\na <b>b</b>\n\nafter </div>\n\nlast");
        let mut shell = open_page(&dir, "a.md", &source);
        for (text, is_centered) in [("after ", true), ("last", false)] {
            let line = measure_line(&mut shell, text);
            let rect = find_text_rect(&shell, text);
            let from_middle = line[0] + line[1] - 2 * rect.x - rect.w;
            assert_eq!(
                from_middle.abs() <= 8,
                is_centered,
                "{skipped} {text} {line:?} {rect:?}"
            );
        }
    }
    for source in [
        "<div align=center>\n\n".repeat(100) + "end",
        "<details open>\n\n".repeat(40) + &"</details>\n\n".repeat(40) + "end",
        "- <div align=center>\n\n  ".repeat(20) + "end",
        "</div></details></a></b>\n\n".repeat(20) + "end",
        "<a href=b><b><i><code>".repeat(200) + "x\n\nend",
        "> <details open><summary>".repeat(30) + "x\n\nend",
    ] {
        assert!(draw_page("tags-endless", "a.md", &source).concat().ends_with("end"));
    }
}

fn collect_bold_texts(shell: &Shell) -> Vec<&str> {
    let solver = shell.view(0).solver();
    (0..solver.elements().len())
        .filter(|&index| solver.elements()[index].font_size & FONT_BOLD != 0)
        .map(|index| solver.element_text(index))
        .collect()
}

fn measure_line(shell: &mut Shell, text: &str) -> [i32; 2] {
    let mut buffers = FrameBuffers::new();
    let frame = buffers.draw(shell);
    let glyphs = filter_primitives(&buffers.primitives[..frame.primitive_count], PRIM_KIND_GLYPH_GRAY);
    let rect = find_text_rect(shell, text);
    let lines = rect.y as f32..(rect.y + rect.h) as f32;
    let line: Vec<_> = glyphs.iter().filter(|glyph| lines.contains(&glyph.pos[1])).collect();
    let start = line.iter().map(|glyph| glyph.pos[0]).fold(f32::MAX, f32::min);
    let end = line
        .iter()
        .map(|glyph| glyph.pos[0] + glyph.size[0])
        .fold(0.0, f32::max);
    [start as i32, end as i32]
}
