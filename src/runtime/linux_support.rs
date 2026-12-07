// Copyright 2026 Victor Stewart
// SPDX-License-Identifier: Apache-2.0

//! Platform-neutral pieces of the Linux runtime backend.
//!
//! Everything here is pure logic or plain filesystem work, so it is compiled on
//! every host and unit tested off Linux. The Linux backend in `linux.rs` is the
//! only runtime user and re-exports the public types.

#![cfg_attr(not(target_os = "linux"), allow(dead_code))]

use std::path::{Path, PathBuf};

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
}
