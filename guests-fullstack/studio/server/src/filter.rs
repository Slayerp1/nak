const LINK_REASON: &str = "Links are not allowed here (a URL, a domain or an email)";
const WORD_REASON: &str = "That word is not allowed here";
const SPELLED_TLDS: [&str; 16] = [
    "com", "net", "org", "io", "gr", "co", "uk", "de", "info", "biz", "xyz", "me", "tv", "ly", "eu", "app",
];
const TOKEN_BREAKS: [char; 16] = [
    ',', ';', '!', '?', '(', ')', '[', ']', '{', '}', '<', '>', '"', '\'', '`', '|',
];

pub(crate) struct Filter {
    words: Vec<String>,
    stems: Vec<String>,
}

impl Filter {
    pub(crate) fn from_list(list: &str) -> Filter {
        let mut words = Vec::new();
        let mut stems = Vec::new();
        for line in list.lines().map(str::trim) {
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            match line.strip_suffix('*') {
                Some(stem) => stems.push(stem.to_lowercase()),
                None => words.push(line.to_lowercase()),
            }
        }
        Filter { words, stems }
    }

    pub(crate) fn find_problem(&self, text: &str) -> Option<&'static str> {
        let lower = text.to_lowercase();
        if has_link(&lower) {
            return Some(LINK_REASON);
        }
        if self.has_listed_word(&lower) {
            return Some(WORD_REASON);
        }
        None
    }

    fn has_listed_word(&self, lower: &str) -> bool {
        let mapped: String = lower.chars().map(map_look_alike).collect();
        let tokens: Vec<&str> = mapped
            .split(|c: char| !c.is_alphabetic())
            .filter(|t| !t.is_empty())
            .collect();
        if tokens.iter().any(|token| self.is_listed(token)) {
            return true;
        }
        let mut joined = String::new();
        for token in tokens.iter().chain(std::iter::once(&"")) {
            if token.chars().count() == 1 {
                joined.push_str(token);
                continue;
            }
            if joined.chars().count() >= 2 && self.is_listed(&joined) {
                return true;
            }
            joined.clear();
        }
        false
    }

    fn is_listed(&self, token: &str) -> bool {
        let squeezed = squeeze_repeats(token);
        let token_len = token.chars().count();
        let matches_word =
            |word: &String| token == word || (squeezed == squeeze_repeats(word) && token_len >= word.chars().count());
        let matches_stem =
            |stem: &String| token.starts_with(stem.as_str()) || squeezed.starts_with(&squeeze_repeats(stem));
        self.words.iter().any(matches_word) || self.stems.iter().any(matches_stem)
    }
}

fn has_link(lower: &str) -> bool {
    if lower.contains("://") || lower.contains("www.") || lower.contains("[at]") || lower.contains("(at)") {
        return true;
    }
    if has_spelled_domain(lower) {
        return true;
    }
    lower
        .split(|c: char| c.is_whitespace() || TOKEN_BREAKS.contains(&c))
        .map(|token| token.trim_matches(|c: char| c == '.' || c == ':' || c == '/'))
        .any(|token| is_email(token) || is_domain(token))
}

fn is_email(token: &str) -> bool {
    match token.split_once('@') {
        Some((user, host)) => !user.is_empty() && is_domain(host),
        None => false,
    }
}

fn is_domain(token: &str) -> bool {
    let host = token.split(['/', '?', '#', ':']).next().unwrap_or("");
    let labels: Vec<&str> = host.split('.').collect();
    if labels.len() < 2 {
        return false;
    }
    let is_label = |label: &&str| !label.is_empty() && label.chars().all(|c| c.is_alphanumeric() || c == '-');
    if !labels.iter().all(is_label) {
        return false;
    }
    let tld = labels[labels.len() - 1];
    let tld_len = tld.chars().count();
    (2..=24).contains(&tld_len) && tld.chars().all(char::is_alphabetic)
}

fn has_spelled_domain(lower: &str) -> bool {
    let words: Vec<&str> = lower
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();
    words
        .windows(2)
        .any(|pair| pair[0] == "dot" && SPELLED_TLDS.contains(&pair[1]))
}

fn map_look_alike(c: char) -> char {
    match c {
        '0' => 'o',
        '1' | '!' => 'i',
        '3' => 'e',
        '4' | '@' => 'a',
        '5' | '$' => 's',
        '7' => 't',
        '8' => 'b',
        other => other,
    }
}

fn squeeze_repeats(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut last = None;
    for c in text.chars() {
        if last != Some(c) {
            out.push(c);
        }
        last = Some(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_links() {
        let f = filter();
        for text in [
            "see https://x.y",
            "go to www.thing",
            "example.com",
            "Visit Example.COM.",
            "mail bot@example.org now",
            "spam dot com",
            "me [at] host",
            "bit.ly/abc",
        ] {
            assert_eq!(f.find_problem(text), Some(LINK_REASON), "{text}");
        }
    }

    #[test]
    fn refuses_listed_words() {
        let f = filter();
        for text in [
            "what a badword",
            "BAAADWORD",
            "n4ughty move",
            "m e a n i e",
            "you m3an1e",
            "verybadwords",
            "poopyheads",
        ] {
            assert_eq!(f.find_problem(text), Some(WORD_REASON), "{text}");
        }
    }

    #[test]
    fn keeps_plain_text() {
        let f = filter();
        for text in [
            "Live from the studio",
            "as you know",
            "pi is 3.14",
            "e.g. this. That too",
            "class assignment",
            "Scunthorpe news",
            "Καλησπέρα σας",
            "dot matrix",
        ] {
            assert_eq!(f.find_problem(text), None, "{text}");
        }
    }

    fn filter() -> Filter {
        Filter::from_list(include_str!("../../words.txt"))
    }
}
