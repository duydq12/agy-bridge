//! Fake `bwrap` for tests: understands the options claude-agy passes, applies `--clearenv`, `--setenv`, `--chdir`, ignores
//! the mounts, then executes the program. It lets the whole pipeline run without namespaces; the real bubblewrap is
//! exercised by `sandbox::tests::real_bwrap_hides_and_confines`.

use std::os::unix::process::CommandExt;
use std::process::Command;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut env: Vec<(String, String)> = std::env::vars().collect();
    let mut chdir: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        match a {
            "--clearenv" => {
                env.clear();
                i += 1;
            }
            "--setenv" => {
                env.retain(|(k, _)| *k != args[i + 1]);
                env.push((args[i + 1].clone(), args[i + 2].clone()));
                i += 3;
            }
            "--chdir" => {
                chdir = Some(args[i + 1].clone());
                i += 2;
            }
            "--bind" | "--ro-bind" | "--bind-try" | "--ro-bind-try" | "--symlink" | "--dev-bind" => i += 3,
            "--proc" | "--dev" | "--tmpfs" | "--dir" | "--unsetenv" | "--remount-ro" => i += 2,
            o if o.starts_with("--") => i += 1,
            _ => break,
        }
    }
    if i >= args.len() {
        eprintln!("fake_bwrap: no program");
        std::process::exit(2);
    }
    let mut c = Command::new(&args[i]);
    c.args(&args[i + 1..]).env_clear().envs(env);
    if let Some(d) = chdir {
        c.current_dir(d);
    }
    let e = c.exec();
    eprintln!("fake_bwrap: cannot exec {}: {}", args[i], e);
    std::process::exit(127);
}
