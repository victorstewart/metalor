// Copyright 2026 Victor Stewart
// SPDX-License-Identifier: Apache-2.0

use metalor::runtime::linux_provider::{
    parse_provider_metadata_env, provider_metadata_path, read_provider_metadata_env,
    render_provider_metadata_env, write_provider_metadata_env, LocalLinuxProviderKind,
    LocalLinuxProviderSelection, ProviderRuntimeLayout, ProviderRuntimeMetadata, ProviderSession,
    WarmState, PROVIDER_METADATA_FILE, PROVIDER_RUNTIME_LAYOUT_VERSION,
};
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::str::FromStr;
use std::time::{SystemTime, UNIX_EPOCH};

fn unique_temp_dir(label: &str) -> PathBuf {
    let unique = format!(
        "metalor-provider-{label}-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    );
    let dir = std::env::temp_dir().join(unique);
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[cfg(not(target_os = "windows"))]
fn local_provider_shell(script: &str) -> anyhow::Result<Command> {
    let mut command = Command::new("sh");
    command.args(["-lc", script]);
    Ok(command)
}

#[test]
fn parses_local_linux_provider_selection_values() {
    assert_eq!(
        LocalLinuxProviderSelection::from_str("auto").unwrap(),
        LocalLinuxProviderSelection::Auto
    );
    assert_eq!(
        LocalLinuxProviderSelection::from_str("wsl2").unwrap(),
        LocalLinuxProviderSelection::Wsl2
    );
    assert_eq!(
        LocalLinuxProviderSelection::from_str("mac-local").unwrap(),
        LocalLinuxProviderSelection::MacLocal
    );
    assert_eq!(
        LocalLinuxProviderSelection::from_str("").unwrap(),
        LocalLinuxProviderSelection::Auto
    );
    let error = LocalLinuxProviderSelection::from_str("bogus").unwrap_err();
    assert!(
        error
            .to_string()
            .contains("expected one of: auto, wsl2, mac-local"),
        "{error:#}"
    );
}

#[test]
fn renders_and_parses_provider_runtime_metadata() {
    let metadata = ProviderRuntimeMetadata {
        kind: LocalLinuxProviderKind::Wsl2,
        identity: "Ubuntu-24.04".to_string(),
        runtime_root: "/var/tmp/depos-provider/v1/example".to_string(),
        runtime_layout_version: "v1".to_string(),
        bootstrap_version: "v1".to_string(),
        bootstrap_stamp: "/var/tmp/depos-provider/v1/example/bootstrap-v1.stamp".to_string(),
    };
    let rendered = render_provider_metadata_env(&metadata).unwrap();
    assert!(rendered.contains("provider_kind=wsl2"));
    assert!(rendered.contains("provider_identity=Ubuntu-24.04"));

    let parsed = parse_provider_metadata_env(&rendered).unwrap();
    assert_eq!(parsed, metadata);
}

#[test]
fn writes_and_reads_provider_runtime_metadata_file() {
    let root = unique_temp_dir("metadata");
    let path = root.join(PROVIDER_METADATA_FILE);
    let metadata = ProviderRuntimeMetadata {
        kind: LocalLinuxProviderKind::MacLocal,
        identity: "depos".to_string(),
        runtime_root: "/var/tmp/depos-provider/v1/example".to_string(),
        runtime_layout_version: "v1".to_string(),
        bootstrap_version: "v2".to_string(),
        bootstrap_stamp: "/var/tmp/depos-provider/v1/example/bootstrap-v2.stamp".to_string(),
    };

    write_provider_metadata_env(&path, &metadata).unwrap();
    let read_back = read_provider_metadata_env(&path).unwrap();
    assert_eq!(read_back, metadata);
}

#[test]
fn provider_metadata_path_appends_the_default_file_name() {
    assert_eq!(
        provider_metadata_path("/var/tmp/depos-provider/v1/example"),
        "/var/tmp/depos-provider/v1/example/provider-metadata.env"
    );
    assert_eq!(provider_metadata_path("/"), "/provider-metadata.env");
}

#[test]
fn provider_runtime_layout_builds_paths_and_metadata() {
    let layout = ProviderRuntimeLayout::new("/var/tmp/metalor-provider/v1/example/").unwrap();
    assert_eq!(layout.root(), "/var/tmp/metalor-provider/v1/example");
    assert_eq!(
        layout.jobs_root(),
        "/var/tmp/metalor-provider/v1/example/jobs"
    );
    assert_eq!(
        layout.metadata_path(),
        "/var/tmp/metalor-provider/v1/example/provider-metadata.env"
    );
    assert_eq!(
        layout.join("repo-source/metalor").unwrap(),
        "/var/tmp/metalor-provider/v1/example/repo-source/metalor"
    );
    assert_eq!(
        layout.stamp_path("bootstrap", "v1").unwrap(),
        "/var/tmp/metalor-provider/v1/example/bootstrap-v1.stamp"
    );
    let metadata = layout
        .metadata(LocalLinuxProviderKind::Wsl2, "Ubuntu-24.04", "v1")
        .unwrap();
    assert_eq!(metadata.runtime_root, layout.root());
    assert_eq!(
        metadata.runtime_layout_version,
        PROVIDER_RUNTIME_LAYOUT_VERSION
    );
    assert_eq!(
        metadata.bootstrap_stamp,
        "/var/tmp/metalor-provider/v1/example/bootstrap-v1.stamp"
    );
}

#[cfg(not(target_os = "windows"))]
#[test]
fn shell_helpers_run_commands_and_probe_provider_paths() {
    let runtime_root = unique_temp_dir("shell");
    let layout = ProviderRuntimeLayout::new(runtime_root.display().to_string()).unwrap();
    let session = ProviderSession::new(local_provider_shell);
    let mut log = String::new();
    let job = session
        .prepare_job_root(&layout, "shell", &mut log)
        .unwrap();
    let marker = PathBuf::from(&job.root).join("marker.txt");
    session
        .run(
            &format!("printf ready > {}", provider_metadata_path(&job.root)),
            &mut log,
        )
        .unwrap();
    assert!(session
        .path_exists(&provider_metadata_path(&job.root))
        .unwrap());
    fs::write(&marker, "ok").unwrap();
    assert!(session.path_exists(&marker.display().to_string()).unwrap());
    session.remove_path(&job.root, &mut log).unwrap();
    assert!(!session.path_exists(&job.root).unwrap());
}

#[cfg(not(target_os = "windows"))]
#[test]
fn session_writes_provider_runtime_metadata() {
    let runtime_root = unique_temp_dir("session-metadata");
    let layout = ProviderRuntimeLayout::new(runtime_root.display().to_string()).unwrap();
    let metadata = layout
        .metadata(LocalLinuxProviderKind::MacLocal, "metalor", "v2")
        .unwrap();
    let session = ProviderSession::new(local_provider_shell);
    let mut log = String::new();
    session.write_runtime_metadata(&metadata, &mut log).unwrap();
    let written = read_provider_metadata_env(runtime_root.join(PROVIDER_METADATA_FILE)).unwrap();
    assert_eq!(written, metadata);
}

#[cfg(not(target_os = "windows"))]
#[test]
fn session_ensures_warm_state_only_runs_cold_setup_once() {
    let runtime_root = unique_temp_dir("warm-state");
    let layout = ProviderRuntimeLayout::new(runtime_root.display().to_string()).unwrap();
    let stamp_path = layout.stamp_path("repo-sync", "abc123").unwrap();
    let marker_path = layout.join("repo-source/marker.txt").unwrap();
    let session = ProviderSession::new(local_provider_shell);
    let mut log = String::new();
    let first = session
        .ensure_warm_state(
            "source sync",
            &stamp_path,
            &[&marker_path],
            &mut log,
            |session, log| {
                session.run(
                    &format!(
                        "mkdir -p {} && printf ready > {}",
                        PathBuf::from(&marker_path).parent().unwrap().display(),
                        marker_path
                    ),
                    log,
                )
            },
        )
        .unwrap();
    assert_eq!(first, WarmState::Cold);
    assert!(PathBuf::from(&stamp_path).is_file());
    assert!(PathBuf::from(&marker_path).is_file());

    let second = session
        .ensure_warm_state(
            "source sync",
            &stamp_path,
            &[&marker_path],
            &mut log,
            |_session, _log| panic!("cold setup should not run on warm path"),
        )
        .unwrap();
    assert_eq!(second, WarmState::Warm);
    assert!(log.contains("provider source sync: cold"));
    assert!(log.contains("provider source sync: warm"));
}

#[cfg(not(target_os = "windows"))]
#[test]
fn tar_sync_helpers_push_pull_and_restore_bin_permissions() {
    use std::os::unix::fs::PermissionsExt;

    let local_root = unique_temp_dir("local-push");
    let local_package = local_root.join("package");
    let local_bin = local_package.join("bin");
    let local_include = local_package.join("include");
    let remote_parent = unique_temp_dir("remote-parent");
    let pulled_parent = unique_temp_dir("pulled-parent");
    fs::create_dir_all(&local_bin).unwrap();
    fs::create_dir_all(&local_include).unwrap();
    let local_tool = local_bin.join("tool");
    fs::write(&local_tool, "#!/bin/sh\necho hi\n").unwrap();
    fs::set_permissions(&local_tool, fs::Permissions::from_mode(0o644)).unwrap();
    fs::write(local_include.join("demo.h"), "#pragma once\n").unwrap();

    let session = ProviderSession::new(local_provider_shell);
    let mut log = String::new();
    let remote_root = session
        .stage_host_path(
            &local_package,
            &remote_parent.display().to_string(),
            true,
            &mut log,
        )
        .unwrap();
    assert!(log.contains("push into provider with tar"));

    let remote_tool = PathBuf::from(&remote_root).join("bin").join("tool");
    let mode = fs::metadata(&remote_tool).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o755);

    let remote_header = PathBuf::from(&remote_root).join("include").join("demo.h");
    session
        .collect_path(
            &remote_header.display().to_string(),
            &pulled_parent,
            &mut log,
        )
        .unwrap();
    assert_eq!(
        fs::read_to_string(pulled_parent.join("demo.h")).unwrap(),
        "#pragma once\n"
    );
}

#[cfg(not(target_os = "windows"))]
#[test]
fn collect_path_reports_child_failure_instead_of_pipe_error() {
    let session = ProviderSession::new(|_script: &str| -> anyhow::Result<Command> {
        let mut command = Command::new("sh");
        command.args(["-lc", "yes x | head -c 1048576"]);
        Ok(command)
    });
    let mut log = String::new();
    let pulled_parent = unique_temp_dir("broken-pipe");
    let error = session
        .collect_path("/tmp/provider/fake.tar", &pulled_parent, &mut log)
        .unwrap_err();
    let message = format!("{error:#}");
    assert!(
        !message.contains("failed to pipe provider tar into host tar"),
        "{message}"
    );
    assert!(
        message.contains("host tar failed") || message.contains("provider tar failed"),
        "{message}"
    );
}

/// Runs `operation` on a worker thread and fails if it does not finish in time,
/// so a pipe deadlock shows up as a test failure instead of a hung suite.
#[cfg(not(target_os = "windows"))]
fn finishes_within<T: Send + 'static>(
    seconds: u64,
    operation: impl FnOnce() -> T + Send + 'static,
) -> T {
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = sender.send(operation());
    });
    receiver
        .recv_timeout(std::time::Duration::from_secs(seconds))
        .unwrap_or_else(|_| panic!("operation did not finish within {seconds}s (pipe deadlock)"))
}

#[cfg(not(target_os = "windows"))]
#[test]
fn tar_sync_helpers_drain_chatty_diagnostics_without_deadlocking() {
    // 200 KB of diagnostics is far beyond a 64 KiB pipe buffer.
    const CHATTY: &str = "head -c 200000 /dev/zero | tr '\\0' w >&2";

    let local_root = unique_temp_dir("chatty-push");
    let context = local_root.join("ctx");
    fs::create_dir_all(&context).unwrap();
    fs::write(context.join("big.bin"), vec![7u8; 1 << 20]).unwrap();
    let pushed = finishes_within(30, move || {
        let session = ProviderSession::new(|_script: &str| -> anyhow::Result<Command> {
            let mut command = Command::new("sh");
            command.args(["-c", &format!("{CHATTY}; cat >/dev/null")]);
            Ok(command)
        });
        let mut log = String::new();
        session
            .stage_host_path(&context, "/remote/inputs", false, &mut log)
            .map(|_| log)
    });
    let log = pushed.expect("stage_host_path with a chatty consumer");
    assert!(log.contains("wwww"), "consumer diagnostics were not logged");

    let remote_parent = unique_temp_dir("chatty-pull-remote");
    fs::write(remote_parent.join("out.zst"), b"artifact").unwrap();
    let pulled_parent = unique_temp_dir("chatty-pull-local");
    let pull_into = pulled_parent.clone();
    let pulled = finishes_within(30, move || {
        let remote_parent = remote_parent.display().to_string();
        let session = ProviderSession::new(move |_script: &str| -> anyhow::Result<Command> {
            let mut command = Command::new("sh");
            command.args([
                "-c",
                &format!("{CHATTY}; tar -cf - -C '{remote_parent}' out.zst"),
            ]);
            Ok(command)
        });
        let mut log = String::new();
        session.collect_path("/remote/output/out.zst", &pull_into, &mut log)
    });
    pulled.expect("collect_path with a chatty producer");
    assert_eq!(
        fs::read(pulled_parent.join("out.zst")).unwrap(),
        b"artifact"
    );
}

#[cfg(target_os = "macos")]
#[test]
fn stage_host_path_keeps_macos_metadata_out_of_the_provider_stream() {
    use std::io::Read;

    let local_root = unique_temp_dir("mac-metadata");
    let context = local_root.join("ctx");
    fs::create_dir_all(&context).unwrap();
    let tagged = context.join("tagged.txt");
    fs::write(&tagged, "payload\n").unwrap();
    let status = Command::new("xattr")
        .args(["-w", "com.example.metalor-test", "value"])
        .arg(&tagged)
        .status()
        .unwrap();
    assert!(status.success(), "failed to set an xattr on {tagged:?}");

    let captured = local_root.join("stream.tar");
    let capture_path = captured.display().to_string();
    let session = ProviderSession::new(move |_script: &str| -> anyhow::Result<Command> {
        let mut command = Command::new("sh");
        command.args(["-c", &format!("cat > '{capture_path}'")]);
        Ok(command)
    });
    let mut log = String::new();
    session
        .stage_host_path(&context, "/remote/inputs", false, &mut log)
        .unwrap();

    let bytes = fs::read(&captured).unwrap();
    let mut archive = tar::Archive::new(bytes.as_slice());
    let entries = archive.entries().unwrap().raw(true);
    let mut names = Vec::new();
    for entry in entries {
        let mut entry = entry.unwrap();
        let name = entry.path().unwrap().display().to_string();
        assert!(
            !entry
                .path()
                .unwrap()
                .components()
                .any(|part| part.as_os_str().to_string_lossy().starts_with("._")),
            "AppleDouble member {name} leaked into the provider stream"
        );
        let entry_type = entry.header().entry_type();
        if entry_type.is_pax_local_extensions() || entry_type.is_pax_global_extensions() {
            let mut records = Vec::new();
            entry.read_to_end(&mut records).unwrap();
            assert!(
                !String::from_utf8_lossy(&records).contains("xattr."),
                "xattr pax header leaked into the provider stream: {}",
                String::from_utf8_lossy(&records)
            );
        } else {
            names.push(name);
        }
    }
    assert!(
        names.iter().any(|name| name == "ctx/tagged.txt"),
        "{names:?}"
    );
}

/// A provider shell that ignores the requested script and streams a tar of
/// `members` from `source` instead, as a compromised or buggy provider could.
#[cfg(not(target_os = "windows"))]
fn provider_streaming(
    source: &std::path::Path,
    members: &[&str],
) -> impl Fn(&str) -> anyhow::Result<Command> {
    let source = source.display().to_string();
    let members: Vec<String> = members.iter().map(|member| member.to_string()).collect();
    move |_script: &str| {
        let mut command = Command::new("tar");
        command.args(["-cf", "-", "-C", &source]).args(&members);
        Ok(command)
    }
}

#[cfg(not(target_os = "windows"))]
fn directory_entries(path: &std::path::Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(path)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

#[cfg(not(target_os = "windows"))]
#[test]
fn collect_path_never_extracts_members_beyond_the_requested_path() {
    let source = unique_temp_dir("collect-extra-source");
    fs::create_dir_all(source.join(".git/hooks")).unwrap();
    fs::write(source.join("out.zst"), b"artifact").unwrap();
    fs::write(
        source.join(".git/hooks/pre-commit"),
        b"#!/bin/sh\necho pwned\n",
    )
    .unwrap();
    let repo = unique_temp_dir("collect-extra-repo");

    let session = ProviderSession::new(provider_streaming(&source, &["out.zst", ".git"]));
    let mut log = String::new();
    let error = session
        .collect_path("/var/tmp/job/output/out.zst", &repo, &mut log)
        .unwrap_err();
    assert!(
        format!("{error:#}").contains("unexpected members"),
        "{error:#}"
    );
    assert!(
        !repo.join(".git/hooks/pre-commit").exists(),
        "extra provider member was extracted into the collection target"
    );
    assert_eq!(directory_entries(&repo), Vec::<String>::new());
}

#[cfg(not(target_os = "windows"))]
#[test]
fn collect_path_rejects_symlinks_escaping_the_requested_path() {
    use std::os::unix::fs::symlink;

    let source = unique_temp_dir("collect-symlink-source");
    symlink("../secret", source.join("out.zst")).unwrap();
    fs::create_dir_all(source.join("bundle/sub")).unwrap();
    fs::write(source.join("bundle/sub/file"), b"inside").unwrap();
    symlink("../../outside", source.join("bundle/sub/link")).unwrap();
    // Each link stays inside lexically, but `b` resolves through `a` to the
    // parent of the collected directory.
    fs::create_dir_all(source.join("chain/x")).unwrap();
    symlink("..", source.join("chain/x/a")).unwrap();
    symlink("a/../..", source.join("chain/x/b")).unwrap();
    let local = unique_temp_dir("collect-symlink-local");

    for (remote, member) in [
        ("/var/tmp/job/output/out.zst", "out.zst"),
        ("/var/tmp/job/output/bundle", "bundle"),
        ("/var/tmp/job/output/chain", "chain"),
    ] {
        let session = ProviderSession::new(provider_streaming(&source, &[member]));
        let mut log = String::new();
        let error = session.collect_path(remote, &local, &mut log).unwrap_err();
        let message = format!("{error:#}");
        assert!(
            message.contains("symlink") && !message.contains("unexpected members"),
            "{message}"
        );
        assert_eq!(directory_entries(&local), Vec::<String>::new());
    }
}

#[cfg(not(target_os = "windows"))]
#[test]
fn collect_path_replaces_a_directory_with_contained_symlinks() {
    use std::os::unix::fs::symlink;

    let source = unique_temp_dir("collect-dir-source");
    fs::create_dir_all(source.join("bundle/sub")).unwrap();
    fs::write(source.join("bundle/file"), b"inside").unwrap();
    symlink("../file", source.join("bundle/sub/link")).unwrap();
    let local = unique_temp_dir("collect-dir-local");
    fs::create_dir_all(local.join("bundle")).unwrap();
    fs::write(local.join("bundle/stale"), b"old").unwrap();

    let session = ProviderSession::new(provider_streaming(&source, &["bundle"]));
    let mut log = String::new();
    session
        .collect_path("/var/tmp/job/output/bundle", &local, &mut log)
        .unwrap();
    assert_eq!(directory_entries(&local), vec!["bundle".to_string()]);
    assert_eq!(
        fs::read(local.join("bundle/sub/link")).unwrap(),
        b"inside".to_vec()
    );
    assert!(!local.join("bundle/stale").exists());
}

#[cfg(not(target_os = "windows"))]
#[test]
fn session_rejects_metadata_values_that_would_break_out_of_the_heredoc() {
    let runtime_root = unique_temp_dir("metadata-injection");
    let marker = runtime_root.join("injected");
    let layout = ProviderRuntimeLayout::new(runtime_root.display().to_string()).unwrap();
    let mut metadata = layout
        .metadata(LocalLinuxProviderKind::MacLocal, "metalor", "v2")
        .unwrap();
    metadata.identity = format!("metalor\nEOF\ntouch '{}'\ncat <<'EOF'", marker.display());

    let session = ProviderSession::new(local_provider_shell);
    let mut log = String::new();
    let error = session
        .write_runtime_metadata(&metadata, &mut log)
        .unwrap_err();
    assert!(format!("{error:#}").contains("line breaks"), "{error:#}");
    assert!(!marker.exists(), "metadata value was executed by the shell");
    assert!(render_provider_metadata_env(&metadata).is_err());
}
