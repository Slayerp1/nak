use std::env;
use std::ffi::{OsStr, OsString};
use std::fmt::Write as _;
use std::fs::{self, OpenOptions};
use std::io::{self, IsTerminal, Write};
use std::iter::Peekable;
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::vec;

use nak_abi::RELEASE_DATE;
use nak_pack::{PackOptions, generate_key, pack_with_options};

const USAGE_EXIT_CODE: u8 = 2;
const DESCRIPTION: &str = "Packs an rv32im ELF into a signed .nak app.";
const ERROR_LABEL: &str = "error:";
const HEADING_STYLE: &str = "1";
const NAME_STYLE: &str = "32";
const ERROR_STYLE: &str = "1;91";
const ANSI_TERMINAL_VARIABLES: [&str; 5] = [
    "TERM",
    "WT_SESSION",
    "COLORTERM",
    "TERM_PROGRAM",
    "TERMINAL_EMULATOR",
];

fn main() -> ExitCode {
    let result = match parse_command(env::args_os().skip(1).collect()) {
        Ok(Action::WriteKey(path)) => write_key(&path),
        Ok(Action::WritePack {
            elf,
            key,
            out,
            title,
            description,
        }) => {
            let options = PackOptions {
                title: title.as_deref(),
                description: description.as_deref(),
            };
            write_pack(&elf, &key, &out, options)
        }
        Ok(Action::PrintHelp) => {
            let mut stdout = io::stdout();
            let _ = stdout.write_all(format_help(supports_colors(&stdout)).as_bytes());
            return ExitCode::SUCCESS;
        }
        Ok(Action::PrintVersion) => {
            let _ = writeln!(io::stdout(), "{}", format_version());
            return ExitCode::SUCCESS;
        }
        Err(message) => {
            let mut stderr = io::stderr();
            let report = format_usage_error(&message, supports_colors(&stderr));
            let _ = stderr.write_all(report.as_bytes());
            return ExitCode::from(USAGE_EXIT_CODE);
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            let label = paint(ERROR_LABEL, ERROR_STYLE, supports_colors(&io::stderr()));
            let _ = writeln!(io::stderr(), "{label} {message}");
            ExitCode::FAILURE
        }
    }
}

fn write_key(path: &Path) -> Result<(), String> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    options.mode(0o600);
    let mut file = options
        .open(path)
        .map_err(|e| format!("cannot create {}: {e}", path.display()))?;
    file.write_all(&generate_key())
        .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    println!("wrote a new 32 byte key to {}", path.display());
    Ok(())
}

fn write_pack(
    elf_path: &Path,
    key_path: &Path,
    out_path: &Path,
    options: PackOptions<'_>,
) -> Result<(), String> {
    let elf = fs::read(elf_path).map_err(|e| format!("cannot read {}: {e}", elf_path.display()))?;
    let key = fs::read(key_path).map_err(|e| format!("cannot read {}: {e}", key_path.display()))?;
    let key: [u8; 32] = key.as_slice().try_into().map_err(|_| {
        format!(
            "{} holds {} bytes and a key is 32 bytes",
            key_path.display(),
            key.len()
        )
    })?;
    let packed = pack_with_options(&elf, &key, options)
        .map_err(|e| format!("{}: {e:?}", elf_path.display()))?;
    fs::write(out_path, &packed.image)
        .map_err(|e| format!("cannot write {}: {e}", out_path.display()))?;
    let sym_path = out_path.with_extension("sym");
    fs::write(&sym_path, packed.format_symbols())
        .map_err(|e| format!("cannot write {}: {e}", sym_path.display()))?;
    println!(
        "wrote {} ({} bytes) and {} ({} symbols)",
        out_path.display(),
        packed.image.len(),
        sym_path.display(),
        packed.symbols.len()
    );
    Ok(())
}

enum Action {
    WriteKey(PathBuf),
    WritePack {
        elf: PathBuf,
        key: PathBuf,
        out: PathBuf,
        title: Option<String>,
        description: Option<String>,
    },
    PrintHelp,
    PrintVersion,
}

fn parse_command(args: Vec<OsString>) -> Result<Action, String> {
    let mut args = args.into_iter().peekable();
    let mut words = Vec::new();
    let mut key = None;
    let mut out = None;
    let mut title = None;
    let mut description = None;
    let mut action = None;
    let mut first_error = None;
    while let Some(arg) = args.next() {
        let result = match arg.to_str() {
            Some("-h" | "--help") => {
                action.get_or_insert(Action::PrintHelp);
                Ok(())
            }
            Some("-V" | "--version") => {
                action.get_or_insert(Action::PrintVersion);
                Ok(())
            }
            Some(flag @ "--key") => read_path(flag, &mut args, &mut key),
            Some(flag @ "--out") => read_path(flag, &mut args, &mut out),
            Some(flag @ "--title") => read_text(flag, &mut args, &mut title),
            Some(flag @ "--description") => read_text(flag, &mut args, &mut description),
            _ if is_flag(&arg) => Err(format!("unknown option '{}'", arg.display())),
            _ => {
                words.push(PathBuf::from(arg));
                Ok(())
            }
        };
        if let Err(error) = result {
            first_error.get_or_insert(error);
        }
    }
    if let Some(action) = action {
        return Ok(action);
    }
    if let Some(error) = first_error {
        return Err(error);
    }
    let mut words = words.into_iter();
    let command = words
        .next()
        .ok_or("nak-pack needs a command, keygen or pack")?;
    let action = match command.to_str() {
        Some("keygen")
            if [
                key.is_none(),
                out.is_none(),
                title.is_none(),
                description.is_none(),
            ]
            .iter()
            .all(|&is_absent| is_absent) =>
        {
            Action::WriteKey(
                words
                    .next()
                    .ok_or("keygen needs the file to write the key to")?,
            )
        }
        Some("keygen") => {
            return Err("keygen takes no --key, --out, --title or --description".to_owned());
        }
        Some("pack") => Action::WritePack {
            elf: words.next().ok_or("pack needs the ELF file")?,
            key: key.ok_or("pack needs --key <file>")?,
            out: out.ok_or("pack needs --out <nak>")?,
            title,
            description,
        },
        _ => return Err(format!("unknown command '{}'", command.display())),
    };
    match words.next() {
        Some(word) => Err(format!("'{}' is one argument too many", word.display())),
        None => Ok(action),
    }
}

fn read_path(
    flag: &str,
    args: &mut Peekable<vec::IntoIter<OsString>>,
    path: &mut Option<PathBuf>,
) -> Result<(), String> {
    let arg = args
        .next_if(|next| !is_flag(next))
        .filter(|arg| !arg.is_empty())
        .ok_or_else(|| format!("{flag} needs a path"))?;
    match path.replace(PathBuf::from(arg)) {
        Some(_) => Err(format!("{flag} is given twice")),
        None => Ok(()),
    }
}

fn read_text(
    flag: &str,
    args: &mut Peekable<vec::IntoIter<OsString>>,
    text: &mut Option<String>,
) -> Result<(), String> {
    let arg = args
        .next_if(|next| !is_flag(next))
        .filter(|arg| !arg.is_empty())
        .ok_or_else(|| format!("{flag} needs a text"))?;
    let arg = arg
        .into_string()
        .map_err(|_| format!("{flag} needs a text in UTF-8"))?;
    match text.replace(arg) {
        Some(_) => Err(format!("{flag} is given twice")),
        None => Ok(()),
    }
}

fn is_flag(arg: &OsStr) -> bool {
    arg.as_encoded_bytes().starts_with(b"-")
}

fn supports_colors(stream: &impl IsTerminal) -> bool {
    stream.is_terminal()
        && !is_set("NO_COLOR")
        && env::var_os("TERM").is_none_or(|term| term != "dumb")
        && (cfg!(not(windows)) || ANSI_TERMINAL_VARIABLES.into_iter().any(is_set))
}

fn is_set(variable: &str) -> bool {
    env::var_os(variable).is_some_and(|value| !value.is_empty())
}

fn format_help(has_colors: bool) -> String {
    let heading = |text: &str| paint(text, HEADING_STYLE, has_colors);
    let name = |text: &str| paint(text, NAME_STYLE, has_colors);
    let mut help = format!(
        "{}\n{DESCRIPTION}\n\n{}\n",
        format_version(),
        format_usage(has_colors)
    );
    let _ = writeln!(help, "{}", heading("COMMANDS"));
    let _ = writeln!(
        help,
        "  {}                 write a new 32 byte signing key to <file>",
        name("keygen")
    );
    let _ = writeln!(
        help,
        "  {}                   sign <elf> into <nak> and its symbols into a .sym",
        name("pack")
    );
    let _ = writeln!(help);
    let _ = writeln!(help, "{}", heading("OPTIONS"));
    let _ = writeln!(
        help,
        "  {} <text>         the title of the app, which replaces the title in its ELF",
        name("--title")
    );
    let _ = writeln!(
        help,
        "  {} <text>   the description of the app, which replaces the one in its ELF",
        name("--description")
    );
    let _ = writeln!(
        help,
        "  {}, {}             print this help",
        name("-h"),
        name("--help")
    );
    let _ = writeln!(
        help,
        "  {}, {}          print the version",
        name("-V"),
        name("--version")
    );
    help
}

fn format_usage(has_colors: bool) -> String {
    let name = |text: &str| paint(text, NAME_STYLE, has_colors);
    format!(
        "{heading}\n  nak-pack {keygen} <file>\n  nak-pack {pack} <elf> {key} <file> {out} <nak> [{title} <text>] [{description} <text>]\n",
        heading = paint("USAGE", HEADING_STYLE, has_colors),
        keygen = name("keygen"),
        pack = name("pack"),
        key = name("--key"),
        out = name("--out"),
        title = name("--title"),
        description = name("--description"),
    )
}

fn format_usage_error(message: &str, has_colors: bool) -> String {
    format!(
        "{label} {message}\n\n{usage}\nRun 'nak-pack --help' for every option.\n",
        label = paint(ERROR_LABEL, ERROR_STYLE, has_colors),
        usage = format_usage(has_colors),
    )
}

fn format_version() -> String {
    let version = env!("CARGO_PKG_VERSION");
    match RELEASE_DATE {
        Some(date) => format!("nak-pack {version} ({date})"),
        None => format!("nak-pack {version}"),
    }
}

fn paint(text: &str, style: &str, has_colors: bool) -> String {
    if has_colors {
        format!("\x1b[{style}m{text}\x1b[0m")
    } else {
        text.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;

    use super::{Action, parse_command};

    fn parse(args: &[&str]) -> Result<Action, String> {
        parse_command(args.iter().map(OsString::from).collect())
    }

    #[test]
    fn the_key_and_the_out_go_in_any_order_and_only_once() {
        assert!(matches!(
            parse(&["pack", "a.elf", "--out", "a.nak", "--key", "dev.key"]),
            Ok(Action::WritePack { elf, key, out, title: None, description: None })
                if elf.as_os_str() == "a.elf" && key.as_os_str() == "dev.key" && out.as_os_str() == "a.nak"
        ));
        assert!(matches!(
            parse(&["pack", "a.elf", "--key", "dev.key", "--out", "a.nak", "--key", "other.key"]),
            Err(message) if message == "--key is given twice"
        ));
    }

    #[test]
    fn a_dash_argument_is_never_a_path() {
        assert!(
            matches!(parse(&["keygen", "-o"]), Err(message) if message == "unknown option '-o'")
        );
        assert!(matches!(
            parse(&["pack", "a.elf", "--key", "-k", "--out", "a.nak"]),
            Err(message) if message == "--key needs a path"
        ));
        assert!(
            matches!(parse(&["keygen", "./-o"]), Ok(Action::WriteKey(path)) if path.as_os_str() == "./-o")
        );
    }

    // Catches a title or a description that the pack drops, one that keygen takes, and one given twice.
    #[test]
    fn the_title_and_the_description_reach_the_pack_once_and_never_keygen() {
        let args = [
            "pack",
            "a.elf",
            "--key",
            "k",
            "--out",
            "a.nak",
            "--title",
            "Ναι",
            "--description",
            "Δύο λέξεις",
        ];
        assert!(matches!(
            parse(&args),
            Ok(Action::WritePack { title: Some(title), description: Some(description), .. })
                if title == "Ναι" && description == "Δύο λέξεις"
        ));
        assert!(matches!(
            parse(&["keygen", "k", "--title", "Ναι"]),
            Err(message) if message == "keygen takes no --key, --out, --title or --description"
        ));
        assert!(matches!(
            parse(&["pack", "a.elf", "--key", "k", "--out", "a.nak", "--title", "A", "--title", "B"]),
            Err(message) if message == "--title is given twice"
        ));
    }
}
