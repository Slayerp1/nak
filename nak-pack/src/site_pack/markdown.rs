use pulldown_cmark::Options;

pub const OPTIONS: Options = Options::ENABLE_TABLES
    .union(Options::ENABLE_STRIKETHROUGH)
    .union(Options::ENABLE_TASKLISTS)
    .union(Options::ENABLE_GFM);

// @WORKAROUND `pulldown-cmark` 0.13.1 with `ENABLE_YAML_STYLE_METADATA_BLOCKS` scans to EOF at every `---` (including
// inside list items), making repeated `1. ---` quadratic. Remove once upstream restricts YAML front matter to file start.
pub fn skip_front_matter(source: &str) -> &str {
    let mut lines = source.split_inclusive('\n').map(|line| (line.len(), line.trim_end()));
    let Some((mut len, "---")) = lines.next() else {
        return source;
    };
    for (index, (line_len, line)) in lines.enumerate() {
        len += line_len;
        match line {
            _ if index == 0 && !starts_with_key(line) => break,
            "---" => return &source[len..],
            _ => {}
        }
    }
    source
}

fn starts_with_key(line: &str) -> bool {
    line.split_once(':')
        .is_some_and(|(key, value)| !key.is_empty() && !key.contains(char::is_whitespace) && !value.starts_with('/'))
}
