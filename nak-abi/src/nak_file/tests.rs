extern crate std;

use std::borrow::ToOwned;
use std::format;

use super::*;

const PC: u32 = 0x1010;

#[test]
fn metadata_refuses_ignorable_characters_and_keeps_the_ones_emoji_and_scripts_need() {
    let refused = [
        '\u{00AD}',
        '\u{115F}',
        '\u{1160}',
        '\u{17B4}',
        '\u{180E}',
        '\u{200B}',
        '\u{2060}',
        '\u{2065}',
        '\u{206F}',
        '\u{3164}',
        '\u{FEFF}',
        '\u{FFA0}',
        '\u{FFF0}',
        '\u{FFFB}',
        '\u{1BCA0}',
        '\u{1D17A}',
        '\u{E0001}',
        '\u{E0080}',
        '\u{E01F0}',
    ];
    for ch in refused {
        let text = format!("a{ch}b");
        assert_eq!(
            validate_metadata_str(text.as_bytes(), MAX_TITLE_BYTES),
            Err(MetadataTextError::ForbiddenChar(ch)),
            "U+{:04X}",
            u32::from(ch)
        );
    }
    let kept = [
        "\u{1F469}\u{200D}\u{1F4BB}",
        "\u{2764}\u{FE0F}",
        "e\u{034F}\u{0301}",
        "\u{1820}\u{180B}",
        "\u{8FBB}\u{E0100}",
        "\u{0645}\u{06CC}\u{200C}\u{062E}\u{0648}\u{0627}\u{0647}\u{0645}",
        "\u{1F3F4}\u{E0067}\u{E0062}\u{E0065}\u{E006E}\u{E0067}\u{E007F}",
    ];
    for text in kept {
        assert_eq!(validate_metadata_str(text.as_bytes(), MAX_TITLE_BYTES), Ok(text));
    }
}

#[test]
fn only_a_printable_name_of_the_innermost_function_over_the_pc_is_found() {
    let find = |lines: &[&str]| {
        let mut table = lines.join("\n");
        table.push('\n');
        find_symbol(table.as_bytes(), PC).map(|found| (found.name.to_owned(), found.offset))
    };
    let nested = ["00001000 64 outer", "00001008 16 inner", "00001010 0 empty"];
    assert_eq!(find(&nested), Some(("inner".to_owned(), 8)));
    let crlf = nested.join("\r\n");
    let found = find_symbol(crlf.as_bytes(), PC).map(|found| found.name);
    assert_eq!(found, Some("inner"));
    let trait_method = "<app::Card as app::Widget>::draw";
    assert_eq!(
        find(&[&format!("00001000 64 {trait_method}")]),
        Some((trait_method.to_owned(), 16))
    );
    assert_eq!(find(&["00001000 64 out\u{1b}[31mer"]), None);
    assert_eq!(find(&["00001000 64 out\u{202e}er"]), None);
    assert_eq!(find(&["00001000 64 out\ter"]), None);
    assert_eq!(find(&["00001000 64 out  er"]), None);
    assert_eq!(find(&["00001000 64  outer"]), None);
    assert_eq!(find(&["00001000 64 outer "]), None);
    assert_eq!(find(&["00002000 16 elsewhere"]), None);
}
