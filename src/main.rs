#![forbid(unsafe_code)]
// SPDX-License-Identifier: GPL-3.0-or-later
//! sigmaos-recovery-boot — failed-boot diagnosis tool.

use recovery_boot as lib;
use std::process::ExitCode;

fn usage() -> ! {
    eprintln!("usage: sigmaos-recovery-boot <cmd> [args]");
    eprintln!("  boots                list journal boots");
    eprintln!("  prev-errors [boot]   errors from a previous boot (default -1)");
    eprintln!("  health               analyze previous boot + current state");
    eprintln!("  plan                 recovery plan for previous boot");
    std::process::exit(2);
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 2 {
        usage();
    }
    match args[1].as_str() {
        "boots" => {
            let out = std::process::Command::new(
                std::env::var("SIGMAOS_JOURNALCTL").unwrap_or_else(|_| "journalctl".into()),
            )
            .args(["--list-boots", "--no-pager"])
            .output();
            match out {
                Ok(o) => {
                    print!("{}", String::from_utf8_lossy(&o.stdout));
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("error: {e}");
                    ExitCode::FAILURE
                }
            }
        }
        "prev-errors" => {
            let boot = args.get(2).map(String::as_str).unwrap_or("-1");
            let out = std::process::Command::new(
                std::env::var("SIGMAOS_JOURNALCTL").unwrap_or_else(|_| "journalctl".into()),
            )
            .args(["-b", boot, "-p", "err", "--no-pager"])
            .output();
            match out {
                Ok(o) => {
                    let text = String::from_utf8_lossy(&o.stdout);
                    let errs = lib::extract_errors(&text);
                    for e in &errs {
                        println!("[{}] {}", e.category.label(), e.line);
                    }
                    eprintln!("{} error lines", errs.len());
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("error: {e}");
                    ExitCode::FAILURE
                }
            }
        }
        "health" | "plan" => {
            let h = lib::analyze_previous();
            if args[1] == "health" {
                if let Some(b) = &h.boot {
                    println!("previous boot: {b}");
                } else {
                    println!("previous boot: (none)");
                }
                println!("system state: {}", h.system_state.as_deref().unwrap_or("?"));
                println!("severity: {}", h.severity);
                println!("error lines: {}", h.errors.len());
                println!("failed units: {}", h.failed_units.len());
                println!("unhealthy: {}", h.unhealthy());
            } else {
                for p in lib::recovery_plan(&h) {
                    println!("- {p}");
                }
            }
            ExitCode::SUCCESS
        }
        _ => usage(),
    }
}
