// Copyright 2026 Victor Stewart
// SPDX-License-Identifier: Apache-2.0

//! Platform-neutral pieces of the Linux runtime backend.
//!
//! Everything here is pure logic or plain filesystem work, so it is compiled on
//! every host and unit tested off Linux. The Linux backend in `linux.rs` is the
//! only runtime user and re-exports the public types.

#![cfg_attr(not(target_os = "linux"), allow(dead_code))]

use anyhow::{bail, Context, Result};
use std::collections::hash_map::RandomState;
use std::ffi::OsStr;
use std::fs;
use std::hash::{BuildHasher, Hasher};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BindMount {
    pub source: PathBuf,
    pub destination: String,
    pub read_only: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ContainerRunCommand {
    pub root: PathBuf,
    pub cwd: String,
    pub mounts: Vec<BindMount>,
    pub env: Vec<(String, String)>,
    pub emulator: Option<String>,
    pub executable: String,
    pub argv: Vec<String>,
}

/// Arguments passed to the hidden runner subcommand after the subcommand name.
///
/// The container argv is emitted after a `--` separator so the runner's option
/// parser can never reinterpret argv entries such as `--env` or `--` as its own
/// options.
pub(crate) fn container_run_trailing_args(
    canonical_root: &Path,
    command: &ContainerRunCommand,
) -> Vec<String> {
    let mut trailing_args = vec![
        String::from("--root"),
        canonical_root.display().to_string(),
        String::from("--cwd"),
        command.cwd.clone(),
    ];
    for mount in &command.mounts {
        trailing_args.push(String::from("--mount-source"));
        trailing_args.push(mount.source.display().to_string());
        trailing_args.push(String::from("--mount-dest"));
        trailing_args.push(mount.destination.clone());
        trailing_args.push(String::from("--mount-mode"));
        trailing_args.push(if mount.read_only {
            String::from("ro")
        } else {
            String::from("rw")
        });
    }
    for (key, value) in &command.env {
        trailing_args.push(String::from("--env"));
        trailing_args.push(format!("{key}={value}"));
    }
    if let Some(emulator) = &command.emulator {
        trailing_args.push(String::from("--emulator"));
        trailing_args.push(emulator.clone());
    }
    trailing_args.push(String::from("--executable"));
    trailing_args.push(command.executable.clone());
    trailing_args.push(String::from("--"));
    trailing_args.extend(command.argv.iter().cloned());
    trailing_args
}

/// A binfmt_misc rule registered for one container command.
///
/// The rule is unregistered by [`PrivateBinfmtRule::unregister`] or, on any
/// early exit or panic, when the guard is dropped.
#[derive(Debug)]
pub(crate) struct PrivateBinfmtRule {
    rule_path: PathBuf,
    registered: bool,
}

impl PrivateBinfmtRule {
    pub(crate) fn register(binfmt_dir: &Path, emulator_path: &str) -> Result<Self> {
        let rule_name = private_binfmt_rule_name(emulator_path)?;
        let registration = qemu_binfmt_registration(&rule_name, emulator_path)
            .with_context(|| format!("unsupported emulator path {emulator_path}"))?;
        fs::write(binfmt_dir.join("register"), registration)
            .context("failed to register private binfmt_misc handler for foreign-arch command")?;
        Ok(Self {
            rule_path: binfmt_dir.join(rule_name),
            registered: true,
        })
    }

    #[cfg(test)]
    fn rule_path(&self) -> &Path {
        &self.rule_path
    }

    pub(crate) fn unregister(mut self) -> Result<()> {
        self.registered = false;
        remove_binfmt_rule(&self.rule_path)
    }
}

impl Drop for PrivateBinfmtRule {
    fn drop(&mut self) {
        if self.registered {
            let _ = remove_binfmt_rule(&self.rule_path);
        }
    }
}

fn remove_binfmt_rule(rule_path: &Path) -> Result<()> {
    if rule_path.exists() {
        fs::write(rule_path, b"-1").with_context(|| {
            format!(
                "failed to unregister private binfmt_misc handler {}",
                rule_path.display()
            )
        })?;
    }
    Ok(())
}

/// Names a binfmt_misc rule uniquely for one registration.
///
/// The runner executes inside `unshare --pid --fork`, where its process id is
/// always 1, so the process id alone made concurrent builds share (and remove)
/// one rule, and a rule left behind by a killed build blocked every later
/// registration. binfmt_misc is host-global unless mounted in a new user
/// namespace, so the name mixes in the time, a per-process counter, and
/// per-call OS-seeded randomness.
pub(crate) fn private_binfmt_rule_name(emulator_path: &str) -> Result<String> {
    let basename = Path::new(emulator_path)
        .file_name()
        .and_then(OsStr::to_str)
        .with_context(|| format!("invalid emulator path {emulator_path}"))?;
    let sanitized = basename.replace(|character: char| !character.is_ascii_alphanumeric(), "-");
    Ok(format!("metalor-{sanitized}-{}", unique_token()))
}

fn unique_token() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let sequence = COUNTER.fetch_add(1, Ordering::Relaxed);
    let mut hasher = RandomState::new().build_hasher();
    hasher.write_u128(nanos);
    hasher.write_u64(sequence);
    hasher.write_u32(std::process::id());
    format!(
        "{}-{:x}-{:016x}",
        std::process::id(),
        nanos,
        hasher.finish()
    )
}

pub(crate) fn qemu_binfmt_registration(rule_name: &str, emulator_path: &str) -> Result<String> {
    let basename = Path::new(emulator_path)
        .file_name()
        .and_then(OsStr::to_str)
        .with_context(|| format!("invalid emulator path {emulator_path}"))?;
    let rule = match basename {
        "qemu-aarch64-static" => {
            ":{name}:M::\\x7fELF\\x02\\x01\\x01\\x00\\x00\\x00\\x00\\x00\\x00\\x00\\x00\\x00\\x02\\x00\\xb7\\x00:\\xff\\xff\\xff\\xff\\xff\\xff\\xff\\x00\\xff\\xff\\xff\\xff\\xff\\xff\\xff\\xff\\xfe\\xff\\xff\\xff:{interpreter}:FP"
        }
        "qemu-riscv64-static" => {
            ":{name}:M::\\x7fELF\\x02\\x01\\x01\\x00\\x00\\x00\\x00\\x00\\x00\\x00\\x00\\x00\\x02\\x00\\xf3\\x00:\\xff\\xff\\xff\\xff\\xff\\xff\\xff\\x00\\xff\\xff\\xff\\xff\\xff\\xff\\xff\\xff\\xfe\\xff\\xff\\xff:{interpreter}:FP"
        }
        "qemu-x86_64-static" => {
            ":{name}:M::\\x7fELF\\x02\\x01\\x01\\x00\\x00\\x00\\x00\\x00\\x00\\x00\\x00\\x00\\x02\\x00\\x3e\\x00:\\xff\\xff\\xff\\xff\\xff\\xff\\xff\\x00\\xff\\xff\\xff\\xff\\xff\\xff\\xff\\xff\\xfe\\xff\\xff\\xff:{interpreter}:FP"
        }
        _ => bail!("unsupported emulator path {emulator_path}"),
    };
    Ok(rule
        .replace("{name}", rule_name)
        .replace("{interpreter}", emulator_path))
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::{Args, Parser, Subcommand};

    // Mirrors the hidden runner CLI that consumers such as Discombobulator
    // expose for `internal-run`.
    #[derive(Parser)]
    struct RunnerCli {
        #[command(subcommand)]
        command: RunnerCommand,
    }

    #[derive(Subcommand)]
    enum RunnerCommand {
        InternalRun(InternalRunCommand),
    }

    #[derive(Args)]
    struct InternalRunCommand {
        #[arg(long)]
        root: PathBuf,
        #[arg(long)]
        cwd: String,
        #[arg(long, value_name = "key=value")]
        env: Vec<String>,
        #[arg(long)]
        emulator: Option<String>,
        #[arg(long)]
        executable: String,
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        argv: Vec<String>,
    }

    fn command_with_argv(argv: &[&str]) -> ContainerRunCommand {
        ContainerRunCommand {
            root: PathBuf::from("/runtime/root"),
            cwd: "/work".to_string(),
            mounts: Vec::new(),
            env: vec![("PATH".to_string(), "/usr/bin:/bin".to_string())],
            emulator: Some("/.metalor-run/qemu-aarch64-static".to_string()),
            executable: "/bin/echo".to_string(),
            argv: argv.iter().map(|value| value.to_string()).collect(),
        }
    }

    #[test]
    fn container_argv_round_trips_through_the_hidden_runner_parser() {
        let cases: &[&[&str]] = &[
            &[],
            &["hello"],
            &["-n", "hi"],
            &["--env", "A=B"],
            &["--root", "/elsewhere"],
            &["--executable", "/bin/false"],
            &["--", "x"],
            &["a", "--", "b"],
            &["--"],
        ];
        for argv in cases {
            let command = command_with_argv(argv);
            let mut args = vec!["tool".to_string(), "internal-run".to_string()];
            args.extend(container_run_trailing_args(&command.root, &command));
            let parsed = match RunnerCli::try_parse_from(&args) {
                Ok(cli) => cli,
                Err(error) => panic!("argv {argv:?} failed to parse from {args:?}: {error}"),
            };
            let RunnerCommand::InternalRun(parsed) = parsed.command;
            assert_eq!(parsed.argv, command.argv, "argv changed for {args:?}");
            assert_eq!(parsed.root, command.root, "root changed for {args:?}");
            assert_eq!(parsed.cwd, command.cwd);
            assert_eq!(parsed.env, vec!["PATH=/usr/bin:/bin".to_string()]);
            assert_eq!(parsed.emulator, command.emulator);
            assert_eq!(parsed.executable, command.executable);
        }
    }

    fn unique_temp_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("metalor-unit-{label}-{}", unique_token()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn private_binfmt_rule_names_are_unique_per_registration() {
        let emulator = "/.metalor-run/qemu-aarch64-static";
        let first = private_binfmt_rule_name(emulator).unwrap();
        let second = private_binfmt_rule_name(emulator).unwrap();
        assert_ne!(first, second, "two registrations shared a binfmt rule name");
        for name in [&first, &second] {
            assert!(name.starts_with("metalor-qemu-aarch64-static-"), "{name}");
            assert!(!name.contains('/'), "{name}");
            assert!(name.len() < 128, "{name}");
        }
    }

    fn simulate_kernel_rule(binfmt_dir: &Path) -> PrivateBinfmtRule {
        let rule =
            PrivateBinfmtRule::register(binfmt_dir, "/.metalor-run/qemu-aarch64-static").unwrap();
        let registration = fs::read_to_string(binfmt_dir.join("register")).unwrap();
        let rule_name = rule.rule_path().file_name().unwrap().to_str().unwrap();
        assert!(
            registration.starts_with(&format!(":{rule_name}:M::")),
            "{registration}"
        );
        // binfmt_misc exposes each registered rule as a file named after it.
        fs::write(rule.rule_path(), "enabled\n").unwrap();
        rule
    }

    #[test]
    fn private_binfmt_rule_is_unregistered_when_the_guard_drops() {
        let binfmt_dir = unique_temp_dir("binfmt-drop");
        let rule = simulate_kernel_rule(&binfmt_dir);
        let rule_path = rule.rule_path().to_path_buf();
        drop(rule);
        assert_eq!(fs::read_to_string(&rule_path).unwrap(), "-1");

        let rule = simulate_kernel_rule(&binfmt_dir);
        let rule_path = rule.rule_path().to_path_buf();
        rule.unregister().unwrap();
        assert_eq!(fs::read_to_string(&rule_path).unwrap(), "-1");
        fs::remove_dir_all(&binfmt_dir).unwrap();
    }
}
