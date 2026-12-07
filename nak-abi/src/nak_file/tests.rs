extern crate std;

use std::format;

use super::*;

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
