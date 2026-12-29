//! Lets cargo use Zig as the C compiler and linker for Linux. See build-deb.cjs.

use std::process::{Command, exit};
use std::{env, fs};

fn main() {
    let mut args = Vec::new();
    for arg in env::args().skip(1) {
        // Long command lines arrive in a file, with one argument per line.
        match arg.strip_prefix('@') {
            Some(file) => args.extend(
                fs::read_to_string(file)
                    .expect("read the argument file")
                    .lines()
                    .map(|line| line.trim_matches('"').replace("\\\\", "\\")),
            ),
            None => args.push(arg),
        }
    }
    let skip = |a: &String| {
        a.starts_with("--target=")
            || a.starts_with("-fuse-ld=")
            || a.starts_with("-B")
            || ["-Wl,-Bstatic", "-Wl,-Bdynamic", "-Wl,--as-needed"].contains(&a.as_str())
    };
    args.retain(|a| !skip(a));
    for arg in &mut args {
        if arg == "-lgcc_s" {
            *arg = "-lunwind".into(); // Zig brings its own.
        }
    }
    let linking = !args.iter().any(|a| a == "-c" || a == "-E");
    let quoted: String = args
        .iter()
        .map(|a| format!("\"{}\"\n", a.replace('\\', "\\\\").replace('"', "\\\"")))
        .collect();
    let list = env::temp_dir().join(format!("zig-args-{}.txt", std::process::id()));
    fs::write(&list, quoted).expect("write the argument file");
    let status = Command::new(env::var("ZIG").expect("ZIG is set by build-deb.cjs"))
        .args([
            "cc",
            "-target",
            &env::var("ZIG_TARGET").expect("ZIG_TARGET"),
        ])
        .arg(format!("@{}", list.display()))
        // Look for the FFmpeg libraries in the package.
        .args(if linking {
            &["-Wl,-rpath,$ORIGIN/../lib"][..]
        } else {
            &[]
        })
        .status()
        .expect("run Zig");
    let _ = fs::remove_file(&list);
    exit(status.code().unwrap_or(1));
}
