use std::ffi::OsString;

// Removes `flag` and the value after it from `args`, and a `flag` at the end without a value
pub(crate) fn take_flag_value(args: &mut Vec<OsString>, flag: &str) -> Option<OsString> {
    let at = args.iter().position(|a| a == flag)?;
    if at + 1 >= args.len() {
        args.remove(at);
        return None;
    }
    let value = args.remove(at + 1);
    args.remove(at);
    Some(value)
}
