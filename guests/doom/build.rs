use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{self, Child, Command};
use std::thread;

const DEFAULT_ZIG: &str = "zig";
const DOOMGENERIC_COMMIT: &str = "e257a09";
const DOOMGENERIC_URL: &str = "https://github.com/ozkl/doomgeneric";
const WAD_BYTES: u64 = 4_196_020;
const WAD_SHA1: &str = "5b2e249b9c5133ec987b3ea77596381dc0d6bc1d";
const ZIG_URL: &str = "https://ziglang.org/download/0.17.1/zig-x86_64-windows-0.17.1.zip";
const ZIG_SHA256: &str = "b03f477a1943673e02aca0f570e8030dffd536ce1f45cbc4d3326ec31159562e";
const LIBRARY_NAME: &str = "doom";
const GUEST_SOURCES: [&str; 2] = ["src/guard.c", "src/hud.c"];
const DOOM_SOURCES: [&str; 80] = [
    "dummy",
    "am_map",
    "doomdef",
    "doomstat",
    "dstrings",
    "d_event",
    "d_items",
    "d_iwad",
    "d_loop",
    "d_main",
    "d_mode",
    "d_net",
    "f_finale",
    "f_wipe",
    "g_game",
    "hu_lib",
    "hu_stuff",
    "info",
    "i_cdmus",
    "i_endoom",
    "i_joystick",
    "i_scale",
    "i_sound",
    "i_system",
    "i_timer",
    "memio",
    "m_argv",
    "m_bbox",
    "m_cheat",
    "m_config",
    "m_controls",
    "m_fixed",
    "m_menu",
    "m_misc",
    "m_random",
    "p_ceilng",
    "p_doors",
    "p_enemy",
    "p_floor",
    "p_inter",
    "p_lights",
    "p_map",
    "p_maputl",
    "p_mobj",
    "p_plats",
    "p_pspr",
    "p_saveg",
    "p_setup",
    "p_sight",
    "p_spec",
    "p_switch",
    "p_telept",
    "p_tick",
    "p_user",
    "r_bsp",
    "r_data",
    "r_draw",
    "r_main",
    "r_plane",
    "r_segs",
    "r_sky",
    "r_things",
    "sha1",
    "sounds",
    "statdump",
    "st_lib",
    "st_stuff",
    "s_sound",
    "tables",
    "v_video",
    "wi_stuff",
    "w_checksum",
    "w_file",
    "w_main",
    "w_wad",
    "z_zone",
    "w_file_stdc",
    "i_input",
    "i_video",
    "doomgeneric",
];
const C_FLAGS: [&str; 15] = [
    "-target",
    "riscv32-freestanding-none",
    "-mcpu=generic_rv32+m+unaligned_scalar_mem",
    "-mno-relax",
    "-O2",
    "-ffreestanding",
    "-fno-sanitize=undefined",
    "-fno-stack-protector",
    "-ffunction-sections",
    "-fdata-sections",
    "-DDOOMGENERIC_RESX=320",
    "-DDOOMGENERIC_RESY=200",
    "-DCMAP256",
    "-w",
    "-c",
];

fn main() {
    println!("cargo:rerun-if-env-changed=DOOM_DIR");
    println!("cargo:rerun-if-env-changed=ZIG");
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=include");
    for source in GUEST_SOURCES {
        println!("cargo:rerun-if-changed={source}");
    }
    let Some(doom_dir) = env::var_os("DOOM_DIR").map(PathBuf::from) else {
        eprintln!(
            "doom.nak needs DOOM_DIR, a folder with doomgeneric/ at commit {DOOMGENERIC_COMMIT} and wad/doom1.wad."
        );
        process::exit(1);
    };
    let zig = env::var_os("ZIG").map_or_else(|| PathBuf::from(DEFAULT_ZIG), PathBuf::from);
    let clone_dir = doom_dir.join("doomgeneric");
    let source_dir = clone_dir.join("doomgeneric");
    let wad = doom_dir.join("wad").join("doom1.wad");
    check_inputs(&clone_dir, &source_dir, &wad, &zig);
    println!("cargo:rerun-if-changed={}", source_dir.display());
    println!("cargo:rerun-if-changed={}", wad.display());
    println!("cargo:rustc-env=DOOM_WAD={}", wad.display());

    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("cargo sets OUT_DIR"));
    let object_dir = out_dir.join("obj");
    fs::create_dir_all(&object_dir).expect("create the object folder in OUT_DIR");
    let manifest_dir = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("cargo sets CARGO_MANIFEST_DIR"));
    let include_dir = manifest_dir.join("include");
    let mut sources: Vec<PathBuf> = DOOM_SOURCES
        .iter()
        .map(|name| source_dir.join(format!("{name}.c")))
        .collect();
    sources.extend(GUEST_SOURCES.map(|source| manifest_dir.join(source)));
    let objects = compile_sources(&zig, &out_dir, &object_dir, &sources, &[&include_dir, &source_dir]);
    let library = out_dir.join(format!("lib{LIBRARY_NAME}.a"));
    let _ = fs::remove_file(&library);
    let mut archive = create_zig_command(&zig, &out_dir);
    archive.arg("ar").arg("rcs").arg(&library).args(&objects);
    wait_for_success(start_command(&mut archive), "zig ar");
    println!("cargo:rustc-link-search=native={}", out_dir.display());
    println!("cargo:rustc-link-lib=static={LIBRARY_NAME}");
}

fn check_inputs(clone_dir: &Path, source_dir: &Path, wad: &Path, zig: &Path) {
    let mut missing = Vec::new();
    if !source_dir.join("doomgeneric.c").is_file() {
        missing.push(format!(
            "doomgeneric at commit {DOOMGENERIC_COMMIT} in {clone}\n    git clone {DOOMGENERIC_URL} {clone}\n    git -C {clone} checkout {DOOMGENERIC_COMMIT}",
            clone = clone_dir.display()
        ));
    }
    if !wad.is_file() {
        missing.push(format!(
            "the shareware doom1.wad 1.9 at {wad}, {WAD_BYTES} bytes, sha1 {WAD_SHA1}",
            wad = wad.display()
        ));
    }
    if !is_zig_found(zig) {
        missing.push(format!(
            "Zig 0.17.1 on PATH, or at the path ZIG names ({zig})\n    {ZIG_URL}\n    sha256 {ZIG_SHA256}",
            zig = zig.display()
        ));
    }
    if missing.is_empty() {
        return;
    }
    eprintln!("doom.nak needs these files outside the repository:");
    for item in &missing {
        eprintln!("  {item}");
    }
    eprintln!("DOOM_DIR and ZIG point the build at other folders.");
    process::exit(1);
}

fn is_zig_found(zig: &Path) -> bool {
    if is_bare_name(zig) {
        return Command::new(zig)
            .arg("version")
            .output()
            .is_ok_and(|output| output.status.success());
    }
    zig.is_file()
}

fn is_bare_name(path: &Path) -> bool {
    path.components().count() == 1 && path.file_name().is_some()
}

fn compile_sources(
    zig: &Path,
    out_dir: &Path,
    object_dir: &Path,
    sources: &[PathBuf],
    include_dirs: &[&Path],
) -> Vec<PathBuf> {
    let objects: Vec<PathBuf> = sources
        .iter()
        .map(|source| {
            let stem = source.file_stem().expect("a C source has a file name");
            object_dir.join(stem).with_extension("o")
        })
        .collect();
    let workers = thread::available_parallelism().map_or(4, |count| count.get());
    let jobs: Vec<(&PathBuf, &PathBuf)> = sources.iter().zip(&objects).collect();
    for batch in jobs.chunks(workers) {
        let children: Vec<(Child, &PathBuf)> = batch
            .iter()
            .map(|&(source, object)| {
                let mut command = create_zig_command(zig, out_dir);
                command.arg("cc").args(C_FLAGS);
                for dir in include_dirs {
                    command.arg("-I").arg(dir);
                }
                command.arg(source).arg("-o").arg(object);
                (start_command(&mut command), source)
            })
            .collect();
        for (child, source) in children {
            wait_for_success(child, &format!("zig cc on {}", source.display()));
        }
    }
    objects
}

fn create_zig_command(zig: &Path, out_dir: &Path) -> Command {
    let cache_dir = out_dir.join("zig-cache");
    let mut command = Command::new(zig);
    command
        .env("ZIG_GLOBAL_CACHE_DIR", &cache_dir)
        .env("ZIG_LOCAL_CACHE_DIR", &cache_dir);
    command
}

fn start_command(command: &mut Command) -> Child {
    command
        .spawn()
        .unwrap_or_else(|error| panic!("start {}: {error}", command.get_program().display()))
}

fn wait_for_success(mut child: Child, task: &str) {
    let status = child.wait().unwrap_or_else(|error| panic!("wait for {task}: {error}"));
    if !status.success() {
        eprintln!("{task} failed with {status}");
        process::exit(1);
    }
}
