use super::has_allocator_setting;

fn check(vars: &[(&str, &str)]) -> bool {
    has_allocator_setting(
        vars.iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned())),
    )
}

#[test]
fn an_environment_that_sets_a_threshold_keeps_its_allocator() {
    assert!(check(&[
        ("PATH", "/bin"),
        ("MALLOC_MMAP_THRESHOLD_", "1048576")
    ]));
    assert!(check(&[("MALLOC_TRIM_THRESHOLD_", "0")]));
    assert!(check(&[(
        "GLIBC_TUNABLES",
        "glibc.malloc.mmap_threshold=65536"
    )]));
    assert!(check(&[(
        "GLIBC_TUNABLES",
        "glibc.malloc.arena_max=2:glibc.malloc.trim_threshold=0"
    )]));
}

#[test]
fn an_environment_without_a_threshold_takes_the_two_of_nakd() {
    assert!(!check(&[("PATH", "/bin"), ("HOME", "/root")]));
    assert!(!check(&[("MALLOC_ARENA_MAX", "4")]));
    assert!(!check(&[("GLIBC_TUNABLES", "glibc.malloc.arena_max=2")]));
}
