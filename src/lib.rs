#![forbid(unsafe_code)]
// SPDX-License-Identifier: GPL-3.0-or-later
//! recovery-boot — failed-boot diagnosis and recovery planning.
//!
//! Real implementation inspired by `journalctl -b -1`,
//! `systemctl --failed`, and Debian/Ubuntu "previous boot failed"
//! recovery flows:
//! - Parse `journalctl --list-boots` → boot table.
//! - Collect errors from the previous boot (`journalctl -b -1 -p err`).
//! - Classify failure severity: kernel panic signature, failed units,
//!   fsck errors, out-of-space, service crash loops.
//! - Emit a recovery plan (reboot to previous kernel, fsck, drop to
//!   rescue.target, check specific units).
//!
//! Env: SIGMAOS_JOURNALCTL (default "journalctl"),
//!      SIGMAOS_SYSTEMCTL (default "systemctl").

use std::fmt;
use std::process::Command;

fn journalctl() -> String {
    std::env::var("SIGMAOS_JOURNALCTL").unwrap_or_else(|_| "journalctl".into())
}
fn systemctl() -> String {
    std::env::var("SIGMAOS_SYSTEMCTL").unwrap_or_else(|_| "systemctl".into())
}

fn run(cmd: &str, args: &[&str]) -> Option<String> {
    let out = Command::new(cmd).args(args).output().ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).to_string())
}

/// One row of `journalctl --list-boots`.
#[derive(Debug, Clone)]
pub struct Boot {
    /// 0 = current, -1 = previous, etc.
    pub idx: i64,
    pub boot_id: String,
    pub first: String,
    pub last: String,
}

impl fmt::Display for Boot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{:+} {} {} → {}",
            self.idx,
            &self.boot_id[..8.min(self.boot_id.len())],
            self.first,
            self.last
        )
    }
}

/// Parse `journalctl --list-boots` output.
/// Format: ` IDX BOOT_ID FIRST LAST` where FIRST/LAST are
/// "Day YYYY-MM-DD HH:MM:SS TZ".
pub fn parse_list_boots(text: &str) -> Vec<Boot> {
    let mut out = vec![];
    for line in text.lines() {
        let t = line.trim();
        if t.is_empty() || t.starts_with("IDX") {
            continue;
        }
        let mut it = t.split_whitespace();
        let (Some(idx), Some(id)) = (it.next(), it.next()) else {
            continue;
        };
        let Ok(idx) = idx.parse::<i64>() else {
            continue;
        };
        // timestamp is 4 tokens per side: "Mon 2026-12-08 09:37:17 IST"
        let toks: Vec<&str> = it.collect();
        if toks.len() < 8 {
            continue;
        }
        let first = toks[..4].join(" ");
        let last = toks[4..8].join(" ");
        out.push(Boot {
            idx,
            boot_id: id.to_string(),
            first,
            last,
        });
    }
    out
}

/// An error/warning line extracted from a boot's journal.
#[derive(Debug, Clone)]
pub struct JournalError {
    /// raw line
    pub line: String,
    /// matched failure category
    pub category: FailureCategory,
}

/// Failure categories we recognize (boot-recovery heuristics).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum FailureCategory {
    /// kernel panic / BUG /Oops
    KernelPanic,
    /// fsck / filesystem errors
    Fsck,
    /// out of space / read-only remount
    DiskSpace,
    /// systemd unit failed
    UnitFailed,
    /// coredump
    Coredump,
    /// mount failures
    Mount,
    /// generic error
    Other,
}

impl FailureCategory {
    pub fn severity(&self) -> u8 {
        match self {
            Self::KernelPanic => 5,
            Self::DiskSpace => 4,
            Self::Fsck => 4,
            Self::Mount => 3,
            Self::UnitFailed => 2,
            Self::Coredump => 1,
            Self::Other => 1,
        }
    }
    pub fn label(&self) -> &'static str {
        match self {
            Self::KernelPanic => "kernel panic",
            Self::Fsck => "filesystem check",
            Self::DiskSpace => "disk space",
            Self::UnitFailed => "unit failure",
            Self::Coredump => "coredump",
            Self::Mount => "mount failure",
            Self::Other => "error",
        }
    }
}

/// Classify a journal line into a failure category.
pub fn classify(line: &str) -> FailureCategory {
    let l = line.to_lowercase();
    if l.contains("kernel panic")
        || l.contains("bug:")
        || l.contains("oops")
        || l.contains("unable to handle kernel")
    {
        FailureCategory::KernelPanic
    } else if l.contains("fsck") || l.contains("filesystem errors") || l.contains("superblock") {
        FailureCategory::Fsck
    } else if l.contains("no space left")
        || l.contains("read-only file system")
        || l.contains("remounting filesystem read-only")
    {
        FailureCategory::DiskSpace
    } else if l.contains("failed to mount") || l.contains("mount error") {
        FailureCategory::Mount
    } else if l.contains("coredump") {
        FailureCategory::Coredump
    } else if l.contains("failed") || l.contains("failure") {
        FailureCategory::UnitFailed
    } else {
        FailureCategory::Other
    }
}

/// Extract error lines from journal text (already filtered by -p err).
pub fn extract_errors(text: &str) -> Vec<JournalError> {
    text.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| JournalError {
            category: classify(l),
            line: l.to_string(),
        })
        .collect()
}

/// Boot health assessment.
#[derive(Debug, Clone)]
pub struct BootHealth {
    pub boot: Option<Boot>,
    pub errors: Vec<JournalError>,
    pub failed_units: Vec<String>,
    pub system_state: Option<String>,
    /// worst severity seen (0 = clean)
    pub severity: u8,
}

impl BootHealth {
    /// Whether the previous boot looks unhealthy.
    pub fn unhealthy(&self) -> bool {
        self.severity >= 3 || (!self.failed_units.is_empty() && self.severity >= 2)
    }
}

/// Recovery recommendations derived from findings.
pub fn recovery_plan(h: &BootHealth) -> Vec<String> {
    let mut plan = vec![];
    let has = |c: FailureCategory| h.errors.iter().any(|e| e.category == c);
    if has(FailureCategory::KernelPanic) {
        plan.push("boot previous kernel via bootloader menu".into());
        plan.push("collect kdump/pstore if available".into());
    }
    if has(FailureCategory::Fsck) {
        plan.push("run fsck on affected filesystems from live media".into());
    }
    if has(FailureCategory::DiskSpace) {
        plan.push("free disk space; check for runaway logs in /var".into());
    }
    if has(FailureCategory::Mount) {
        plan.push("inspect /etc/fstab and mount units".into());
    }
    if !h.failed_units.is_empty() {
        plan.push(format!(
            "investigate failed units: {}",
            h.failed_units.join(", ")
        ));
    }
    if plan.is_empty() && h.unhealthy() {
        plan.push("review journalctl -b -1 for details".into());
        plan.push("consider booting rescue.target or emergency.target".into());
    }
    if plan.is_empty() {
        plan.push("no recovery actions indicated".into());
    }
    plan
}

/// Live analysis: previous boot errors + current failed units + state.
pub fn analyze_previous() -> BootHealth {
    let boots = run(&journalctl(), &["--list-boots", "--no-pager"])
        .map(|t| parse_list_boots(&t))
        .unwrap_or_default();
    let prev = boots.iter().find(|b| b.idx == -1).cloned();
    let errors = run(&journalctl(), &["-b", "-1", "-p", "err", "--no-pager"])
        .map(|t| extract_errors(&t))
        .unwrap_or_default();
    let failed_units = run(&systemctl(), &["--failed", "--no-legend", "--no-pager"])
        .map(|t| {
            t.lines()
                .filter_map(|l| {
                    let mut it = l.split_whitespace();
                    let first = it.next()?;
                    // lines look like "● unit.service ..." — skip marker
                    let name = if first == "●" { it.next()? } else { first };
                    Some(name.trim_end_matches('.').to_string())
                })
                .collect()
        })
        .unwrap_or_default();
    // is-system-running exits nonzero on degraded — capture stdout anyway
    let system_state = Command::new(systemctl())
        .arg("is-system-running")
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty());
    let severity = errors
        .iter()
        .map(|e| e.category.severity())
        .max()
        .unwrap_or(0);
    BootHealth {
        boot: prev,
        errors,
        failed_units,
        system_state,
        severity,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn list_boots_parse() {
        let t = " 0 70a15bb691dc40c086d937dc42fd062b Thu 2026-10-15 21:28:12 IST Tue 2026-12-08 09:37:17 IST\n -1 560e42a313744a65944c676edc9e7e5a Thu 2026-10-15 21:28:12 IST Tue 2026-12-08 07:34:12 IST\n";
        let b = parse_list_boots(t);
        assert_eq!(b.len(), 2);
        assert_eq!(b[0].idx, 0);
        assert_eq!(b[1].idx, -1);
        assert_eq!(b[0].boot_id.len(), 32);
        assert!(b[0].last.contains("2026-12-08"));
    }

    #[test]
    fn classify_categories() {
        assert_eq!(
            classify("kernel: Kernel panic - not syncing"),
            FailureCategory::KernelPanic
        );
        assert_eq!(classify("fsck.ext4: error"), FailureCategory::Fsck);
        assert_eq!(
            classify("No space left on device"),
            FailureCategory::DiskSpace
        );
        assert_eq!(
            classify("systemd[1]: cron.service: Failed with result 'exit-code'"),
            FailureCategory::UnitFailed
        );
        assert_eq!(classify("random info line"), FailureCategory::Other);
    }

    #[test]
    fn severity_ordering() {
        assert!(FailureCategory::KernelPanic.severity() > FailureCategory::UnitFailed.severity());
        assert!(FailureCategory::DiskSpace.severity() > FailureCategory::Coredump.severity());
    }

    #[test]
    fn plan_for_kernel_panic() {
        let h = BootHealth {
            boot: None,
            errors: vec![JournalError {
                line: "kernel panic".into(),
                category: FailureCategory::KernelPanic,
            }],
            failed_units: vec![],
            system_state: None,
            severity: 5,
        };
        let plan = recovery_plan(&h);
        assert!(plan.iter().any(|p| p.contains("previous kernel")));
        assert!(h.unhealthy());
    }

    #[test]
    fn plan_clean() {
        let h = BootHealth {
            boot: None,
            errors: vec![],
            failed_units: vec![],
            system_state: Some("running".into()),
            severity: 0,
        };
        assert!(!h.unhealthy());
        let plan = recovery_plan(&h);
        assert!(plan.iter().any(|p| p.contains("no recovery")));
    }

    #[test]
    fn extract_errors_filters() {
        let t = "line one\n\nline two\n";
        let e = extract_errors(t);
        assert_eq!(e.len(), 2);
    }
}
