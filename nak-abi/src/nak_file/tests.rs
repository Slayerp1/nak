extern crate std;

use std::format;

use super::*;

#[test]
fn metadata_refuses_characters_that_draw_no_mark_and_keeps_the_joiners_and_the_tags() {
    let refused = [
        '\u{00AD}', '\u{115F}', '\u{1160}', '\u{180E}', '\u{200B}', '\u{2060}', '\u{2064}', '\u{3164}', '\u{FEFF}',
        '\u{FFA0}',
    ];
    for ch in refused {
        let text = format!("a{ch}b");
        assert_eq!(
            validate_metadata_str(text.as_bytes(), MAX_TITLE_SIZE),
            Err(MetadataTextError::ForbiddenChar(ch)),
            "U+{:04X}",
            u32::from(ch)
        );
    }
    let kept = [
        "\u{1F469}\u{200D}\u{1F4BB}",
        "\u{0645}\u{06CC}\u{200C}\u{062E}\u{0648}\u{0627}\u{0647}\u{0645}",
        "\u{1F3F4}\u{E0067}\u{E0062}\u{E0065}\u{E006E}\u{E0067}\u{E007F}",
    ];
    for text in kept {
        assert_eq!(validate_metadata_str(text.as_bytes(), MAX_TITLE_SIZE), Ok(text));
    }
}
