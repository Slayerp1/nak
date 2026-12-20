use std::io::{self, ErrorKind};

use nak_abi::update::{ChangelogLine, ReleaseVersion, parse_changelog_line, validate_changelog};

const UNRELEASED_HEADING: &str = "## Unreleased";

/// Validates and returns the `CHANGELOG.md` text to embed, or `None` when the file is absent in a non-release build.
///
/// When `release` is `Some`, the file must exist and start with that version. A build that is not a release accepts
/// a `## Unreleased` section above the releases and embeds the releases below it. Any unreadable or malformed file
/// fails every build.
pub fn check_embedded_changelog(read: io::Result<String>, release: Option<&str>) -> Result<Option<String>, String> {
    let text = match read {
        Ok(text) => text,
        Err(error) if error.kind() == ErrorKind::NotFound && release.is_none() => return Ok(None),
        Err(error) => return Err(format!("cannot read CHANGELOG.md: {error}")),
    };
    let text = match text.lines().next() {
        Some(UNRELEASED_HEADING) if release.is_some() => {
            return Err(format!(
                "CHANGELOG.md starts with {UNRELEASED_HEADING}, which a release names by its version"
            ));
        }
        Some(UNRELEASED_HEADING) => split_off_unreleased(&text)?,
        _ => text,
    };
    let first = validate_changelog(&text).map_err(|error| format!("CHANGELOG.md {error}"))?;
    if let Some(release) = release {
        let version = ReleaseVersion::parse(release).ok_or_else(|| format!("{release} is not a release version"))?;
        if first != version {
            return Err(format!(
                "CHANGELOG.md starts with v{first}, and this build is v{version}"
            ));
        }
    }
    Ok(Some(text))
}

fn split_off_unreleased(text: &str) -> Result<String, String> {
    for (line, number) in text.lines().zip(1usize..).skip(1) {
        match parse_changelog_line(line) {
            Some(ChangelogLine::Section(_) | ChangelogLine::Item(_) | ChangelogLine::Blank) => {}
            Some(ChangelogLine::Release { .. }) => {
                let released: Vec<&str> = text.lines().skip(number - 1).collect();
                return Ok(released.join("\n") + "\n");
            }
            None => {
                return Err(format!(
                    "CHANGELOG.md has line {number}, which is not a section, an item or an empty line"
                ));
            }
        }
    }
    Err(format!("CHANGELOG.md has no release below {UNRELEASED_HEADING}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const CHANGELOG: &str = "## v0.2.0 (2026-12-09)\n\n### Added\n\n- Updates\n";

    // Catches a release build that embeds a history whose top release is another version, which offers its own
    // release as an update, a release build without the file, a file that cannot be read embedded as no history, and a
    // release built with its section still named Unreleased
    #[test]
    fn a_release_embeds_a_history_that_starts_with_its_own_version_and_only_a_missing_file_embeds_none() {
        let read = || Ok(CHANGELOG.to_owned());
        let missing = || Err(io::Error::from(ErrorKind::NotFound));
        let unreadable = || Err(io::Error::from(ErrorKind::InvalidData));
        assert_eq!(
            check_embedded_changelog(read(), Some("0.2.0")),
            Ok(Some(CHANGELOG.to_owned()))
        );
        assert_eq!(check_embedded_changelog(read(), None), Ok(Some(CHANGELOG.to_owned())));
        assert!(check_embedded_changelog(read(), Some("0.1.0")).is_err());
        assert_eq!(check_embedded_changelog(missing(), None), Ok(None));
        assert!(check_embedded_changelog(missing(), Some("0.2.0")).is_err());
        assert!(check_embedded_changelog(unreadable(), None).is_err());
        assert!(check_embedded_changelog(Ok("## v0.2.0\n".to_owned()), None).is_err());
        let unreleased = || {
            Ok(format!(
                "{UNRELEASED_HEADING}\n\n### Changed\n\n- Sliders\n\n{CHANGELOG}"
            ))
        };
        assert_eq!(
            check_embedded_changelog(unreleased(), None),
            Ok(Some(CHANGELOG.to_owned()))
        );
        assert!(check_embedded_changelog(unreleased(), Some("0.2.0")).is_err());
        let bad_line = Ok(format!("{UNRELEASED_HEADING}\n\nSliders\n\n{CHANGELOG}"));
        assert!(check_embedded_changelog(bad_line, None).is_err());
    }
}
