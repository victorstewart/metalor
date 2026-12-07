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
use std::path::{Component, Path, PathBuf};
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

pub(crate) const ROOT_SENTINEL: &str = ".metalor-root";

pub(crate) fn write_runtime_root_sentinel(root: &Path, canonical_prefix: &Path) -> Result<()> {
    let sentinel_path = prepare_runtime_root_sentinel_path(root)?;
    fs::write(
        &sentinel_path,
        canonical_prefix.as_os_str().as_encoded_bytes(),
    )
    .with_context(|| {
        format!(
            "failed to write runtime root sentinel {}",
            sentinel_path.display()
        )
    })?;
    Ok(())
}

/// Verifies the sentinel written by [`write_runtime_root_sentinel`] and removes
/// it.
///
/// The sentinel records a host path, so it must not stay in the rootfs: it would
/// be visible to the container command and captured into any artifact or digest
/// taken from the rootfs afterwards. Each re-exec command writes a fresh one.
pub(crate) fn consume_runtime_root_sentinel(root: &Path, canonical_prefix: &Path) -> Result<()> {
    reject_host_symlink_path(root, "container root")?;
    let sentinel_path = root.join(ROOT_SENTINEL);
    let metadata = fs::symlink_metadata(&sentinel_path)
        .with_context(|| format!("missing runtime root sentinel {}", sentinel_path.display()))?;
    if metadata.file_type().is_symlink() {
        bail!(
            "runtime root sentinel {} must not be a symlink",
            sentinel_path.display()
        );
    }
    if !metadata.is_file() {
        bail!(
            "runtime root sentinel {} must be a file",
            sentinel_path.display()
        );
    }
    let expected = canonical_prefix.as_os_str().as_encoded_bytes();
    let actual = fs::read(&sentinel_path)
        .with_context(|| format!("missing runtime root sentinel {}", sentinel_path.display()))?;
    if actual != expected {
        bail!(
            "runtime root sentinel {} did not match the declared runtime root prefix",
            sentinel_path.display()
        );
    }
    fs::remove_file(&sentinel_path).with_context(|| {
        format!(
            "failed to remove runtime root sentinel {}",
            sentinel_path.display()
        )
    })?;
    Ok(())
}

pub(crate) fn reject_host_symlink_path(path: &Path, context: &str) -> Result<()> {
    let metadata = fs::symlink_metadata(path)
        .with_context(|| format!("failed to inspect {} {}", context, path.display()))?;
    if metadata.file_type().is_symlink() {
        bail!("{context} {} traverses a symlink", path.display());
    }
    Ok(())
}

fn prepare_runtime_root_sentinel_path(root: &Path) -> Result<PathBuf> {
    reject_host_symlink_path(root, "container root")?;
    let sentinel_path = root.join(ROOT_SENTINEL);
    match fs::symlink_metadata(&sentinel_path) {
        Ok(metadata) => {
            if metadata.file_type().is_symlink() {
                bail!(
                    "runtime root sentinel {} must not be a symlink",
                    sentinel_path.display()
                );
            }
            if !metadata.is_file() {
                bail!(
                    "runtime root sentinel {} must be a file",
                    sentinel_path.display()
                );
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(&sentinel_path)
                .with_context(|| {
                    format!(
                        "failed to create runtime root sentinel {}",
                        sentinel_path.display()
                    )
                })?;
        }
        Err(error) => {
            return Err(error).with_context(|| {
                format!(
                    "failed to inspect runtime root sentinel {}",
                    sentinel_path.display()
                )
            });
        }
    }
    Ok(sentinel_path)
}

pub(crate) fn validate_container_absolute_path(path: &str, context: &str) -> Result<()> {
    let path = Path::new(path);
    if !path.is_absolute() {
        bail!("{context} must be absolute: {}", path.display());
    }
    for component in path.components() {
        match component {
            Component::RootDir | Component::Normal(_) => {}
            Component::CurDir => {}
            Component::ParentDir => {
                bail!("{context} must not contain '..': {}", path.display())
            }
            Component::Prefix(_) => bail!("unsupported {context}: {}", path.display()),
        }
    }
    Ok(())
}

pub(crate) fn prepare_container_mount_target(
    root: &Path,
    destination: &str,
    expect_directory: bool,
    context: &str,
) -> Result<PathBuf> {
    validate_container_absolute_path(destination, context)?;
    let relative = destination.trim_start_matches('/');
    if relative.is_empty() {
        if expect_directory {
            return Ok(root.to_path_buf());
        }
        bail!("{context} must not be /");
    }

    let mut current = root.to_path_buf();
    reject_host_symlink_path(&current, context)?;
    let components: Vec<_> = Path::new(relative).components().collect();
    for (index, component) in components.iter().enumerate() {
        let Component::Normal(part) = component else {
            bail!("{context} must be absolute: {destination}");
        };
        current.push(part);
        let is_last = index + 1 == components.len();
        match fs::symlink_metadata(&current) {
            Ok(metadata) => {
                if metadata.file_type().is_symlink() {
                    bail!(
                        "{context} {} traverses a symlink at {}",
                        destination,
                        current.display()
                    );
                }
                if is_last {
                    if expect_directory && !metadata.is_dir() {
                        bail!(
                            "{context} {} already exists as a non-directory at {}",
                            destination,
                            current.display()
                        );
                    }
                    if !expect_directory && metadata.is_dir() {
                        bail!(
                            "{context} {} already exists as a directory at {}",
                            destination,
                            current.display()
                        );
                    }
                } else if !metadata.is_dir() {
                    bail!(
                        "{context} {} traverses a non-directory path component at {}",
                        destination,
                        current.display()
                    );
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                if is_last {
                    if expect_directory {
                        fs::create_dir(&current).with_context(|| {
                            format!(
                                "failed to create mount target directory {}",
                                current.display()
                            )
                        })?;
                    } else {
                        fs::OpenOptions::new()
                            .create_new(true)
                            .write(true)
                            .open(&current)
                            .with_context(|| {
                                format!("failed to create mount target file {}", current.display())
                            })?;
                    }
                } else {
                    fs::create_dir(&current).with_context(|| {
                        format!(
                            "failed to create intermediate mount target directory {}",
                            current.display()
                        )
                    })?;
                }
            }
            Err(error) => {
                return Err(error).with_context(|| {
                    format!("failed to inspect mount target {}", current.display())
                });
            }
        }
    }
    Ok(current)
}

/// Prepares `<root>/proc` for the procfs mount without following a symlink or
/// non-directory the rootfs may contain there (which would otherwise mount
/// procfs over a host path).
pub(crate) fn prepare_proc_mount_target(root: &Path) -> Result<PathBuf> {
    prepare_container_mount_target(root, "/proc", true, "container proc mount target")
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

    #[test]
    fn runtime_root_sentinel_is_consumed_before_the_command_runs() {
        let prefix = unique_temp_dir("sentinel-prefix");
        let root = prefix.join("root");
        fs::create_dir_all(&root).unwrap();
        let sentinel = root.join(ROOT_SENTINEL);

        // build_*_reexec_command writes it; the isolated runner checks it.
        write_runtime_root_sentinel(&root, &prefix).unwrap();
        assert!(sentinel.is_file());
        consume_runtime_root_sentinel(&root, &prefix).unwrap();
        assert!(
            !sentinel.exists(),
            "runtime root sentinel leaked into the rootfs after verification"
        );

        let error = consume_runtime_root_sentinel(&root, &prefix).unwrap_err();
        assert!(
            format!("{error:#}").contains("missing runtime root sentinel"),
            "{error:#}"
        );
        assert!(!sentinel.exists());

        write_runtime_root_sentinel(&root, &prefix).unwrap();
        let other_prefix = unique_temp_dir("sentinel-other-prefix");
        let error = consume_runtime_root_sentinel(&root, &other_prefix).unwrap_err();
        assert!(format!("{error:#}").contains("did not match"), "{error:#}");
        fs::remove_dir_all(&prefix).unwrap();
        fs::remove_dir_all(&other_prefix).unwrap();
    }

    // Container paths such as `/proc` are only absolute on Unix hosts.
    #[cfg(unix)]
    #[test]
    fn proc_mount_target_never_follows_rootfs_symlinks() {
        let base = unique_temp_dir("proc-target");
        let outside = base.join("host-outside");
        fs::create_dir_all(&outside).unwrap();

        let linked_root = base.join("linked-root");
        fs::create_dir_all(&linked_root).unwrap();
        std::os::unix::fs::symlink(&outside, linked_root.join("proc")).unwrap();
        let error = prepare_proc_mount_target(&linked_root).unwrap_err();
        assert!(
            format!("{error:#}").contains("traverses a symlink"),
            "{error:#}"
        );

        let file_root = base.join("file-root");
        fs::create_dir_all(&file_root).unwrap();
        fs::write(file_root.join("proc"), b"not a directory").unwrap();
        assert!(prepare_proc_mount_target(&file_root).is_err());

        let fresh_root = base.join("fresh-root");
        fs::create_dir_all(&fresh_root).unwrap();
        let target = prepare_proc_mount_target(&fresh_root).unwrap();
        assert_eq!(target, fresh_root.join("proc"));
        assert!(target.is_dir());
        assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);
        fs::remove_dir_all(&base).unwrap();
    }
}
