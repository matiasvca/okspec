//! CLI integration tests for Milestone 1 (`TASK-010`, `REQ-001`, `REQ-002`, `REQ-003`, `REQ-006`).

use std::fs;
use std::path::Path;
use std::process::Command;

fn okspec_bin() -> Command {
    Command::new(env!("CARGO_BIN_EXE_okspec"))
}

fn copy_dir_recursive(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).expect("mkdir dst");
    for entry in fs::read_dir(src).expect("read_dir") {
        let entry = entry.expect("dir entry");
        let ty = entry.file_type().expect("file_type");
        let dest_path = dst.join(entry.file_name());
        if ty.is_dir() {
            copy_dir_recursive(&entry.path(), &dest_path);
        } else {
            fs::copy(entry.path(), dest_path).expect("copy file");
        }
    }
}

#[test]
fn cli_bare_invocation_prints_welcome_banner_cleanly() {
    let plain = okspec_bin().output().expect("run bare okspec");
    assert!(plain.status.success(), "okspec sin argumentos debe salir con 0");

    let stdout = String::from_utf8_lossy(&plain.stdout);
    assert!(stdout.contains("██████╗"), "Falta el banner Unicode:\n{stdout}");
    assert!(stdout.contains("Local-First Agentic SDD Workbench"));
    assert!(stdout.contains("okspec --help"));
    assert!(
        !stdout.contains("\x1b["),
        "En salida redirigida (no TTY) no debe emitir secuencias ANSI:\n{stdout}"
    );

    let forced = okspec_bin()
        .env("CLICOLOR_FORCE", "1")
        .env_remove("NO_COLOR")
        .output()
        .expect("run bare okspec with CLICOLOR_FORCE");
    assert!(forced.status.success());
    let colored = String::from_utf8_lossy(&forced.stdout);
    assert!(colored.contains("\x1b[38;2;109;40;217m"));
    assert!(colored.contains("\x1b[38;2;248;250;252m"));
}

#[test]
fn cli_help_displays_all_milestone_1_subcommands() {
    let output = okspec_bin().arg("--help").output().expect("run --help");
    assert!(output.status.success(), "okspec --help debe salir con 0");

    let stdout = String::from_utf8_lossy(&output.stdout);
    for cmd in [
        "init", "next", "review", "edit", "ok", "status", "trace", "export",
    ] {
        assert!(
            stdout.contains(cmd),
            "Subcomando `{cmd}` ausente en --help:\n{stdout}"
        );
    }
}

#[test]
fn cli_init_status_trace_flow_succeeds_in_temp_dir_greenfield_and_brownfield() {
    // 1. Greenfield directory: init -> status -> trace
    let green_temp = tempfile::tempdir().expect("tempdir greenfield");
    let config_home = tempfile::tempdir().expect("tempdir home");

    let init_out = okspec_bin()
        .env("OKSPEC_HOME", config_home.path())
        .args(["-C"])
        .arg(green_temp.path())
        .args(["init", "--name", "demo-green"])
        .output()
        .expect("run init");
    assert!(
        init_out.status.success(),
        "init falló: {}",
        String::from_utf8_lossy(&init_out.stderr)
    );
    let init_stdout = String::from_utf8_lossy(&init_out.stdout);
    assert!(init_stdout.contains("greenfield"));
    assert!(init_stdout.contains("full"));
    assert!(green_temp.path().join("docs/sdd/lock.json").exists());
    assert!(green_temp.path().join(".okspec/state.db").exists());

    // Duplicate init without --force must fail cleanly.
    let dup_out = okspec_bin()
        .env("OKSPEC_HOME", config_home.path())
        .args(["-C"])
        .arg(green_temp.path())
        .arg("init")
        .output()
        .expect("run duplicate init");
    assert!(!dup_out.status.success());

    // `status`
    let status_out = okspec_bin()
        .env("OKSPEC_HOME", config_home.path())
        .args(["-C"])
        .arg(green_temp.path())
        .arg("status")
        .output()
        .expect("run status");
    assert!(
        status_out.status.success(),
        "status falló: {}",
        String::from_utf8_lossy(&status_out.stderr)
    );
    let status_stdout = String::from_utf8_lossy(&status_out.stdout);
    assert!(status_stdout.contains("demo-green"));
    assert!(status_stdout.contains("g0_intent"));
    assert!(status_stdout.contains("pending"));

    // `trace`
    let trace_out = okspec_bin()
        .env("OKSPEC_HOME", config_home.path())
        .args(["-C"])
        .arg(green_temp.path())
        .arg("trace")
        .output()
        .expect("run trace");
    assert!(
        trace_out.status.success(),
        "trace falló: {}",
        String::from_utf8_lossy(&trace_out.stderr)
    );

    // 2. Brownfield directory with `--lite` updates `.gitignore` with `.okspec/`.
    let brown_temp = tempfile::tempdir().expect("tempdir brownfield");
    fs::write(
        brown_temp.path().join("Cargo.toml"),
        "[package]\nname = \"existing-app\"\nversion = \"0.1.0\"\n",
    )
    .expect("write Cargo.toml");

    let brown_init = okspec_bin()
        .env("OKSPEC_HOME", config_home.path())
        .args(["-C"])
        .arg(brown_temp.path())
        .args(["init", "--lite"])
        .output()
        .expect("run brownfield init");
    assert!(
        brown_init.status.success(),
        "brownfield init falló: {}",
        String::from_utf8_lossy(&brown_init.stderr)
    );
    let brown_stdout = String::from_utf8_lossy(&brown_init.stdout);
    assert!(brown_stdout.contains("brownfield"));
    assert!(brown_stdout.contains("lite"));
    let gitignore =
        fs::read_to_string(brown_temp.path().join(".gitignore")).expect("read .gitignore");
    assert!(gitignore.contains(".okspec/"));
}

#[test]
fn cli_status_trace_review_and_export_work_on_cloned_dogfooding_sdd_docs() {
    let repo_root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let temp = tempfile::tempdir().expect("tempdir dogfooding clone");
    let config_home = tempfile::tempdir().expect("tempdir home");
    copy_dir_recursive(&repo_root.join("docs/sdd"), &temp.path().join("docs/sdd"));

    // `status` hydrates SQLite from lock.json and reports G0..G3 approved with 0 stale.
    let status_out = okspec_bin()
        .env("OKSPEC_HOME", config_home.path())
        .args(["-C"])
        .arg(temp.path())
        .arg("status")
        .output()
        .expect("run status");
    assert!(
        status_out.status.success(),
        "status falló: {}",
        String::from_utf8_lossy(&status_out.stderr)
    );
    let status_stdout = String::from_utf8_lossy(&status_out.stdout);
    assert!(status_stdout.contains("g0_intent"));
    assert!(status_stdout.contains("g3_plan"));
    assert!(status_stdout.contains("0 stale"));

    // `trace` prints the full INT -> REQ -> ADR -> TASK coverage summary.
    let trace_out = okspec_bin()
        .env("OKSPEC_HOME", config_home.path())
        .args(["-C"])
        .arg(temp.path())
        .arg("trace")
        .output()
        .expect("run trace");
    assert!(trace_out.status.success());
    let trace_stdout = String::from_utf8_lossy(&trace_out.stdout);
    assert!(trace_stdout.contains("INT-001"));
    assert!(trace_stdout.contains("REQ-001"));
    assert!(trace_stdout.contains("TASK-001"));
    assert!(trace_stdout.contains("11/11"));

    // `review g0` runs live Spec Linter with 0 errors.
    let review_out = okspec_bin()
        .env("OKSPEC_HOME", config_home.path())
        .args(["-C"])
        .arg(temp.path())
        .args(["review", "g0"])
        .output()
        .expect("run review g0");
    assert!(review_out.status.success());
    let review_stdout = String::from_utf8_lossy(&review_out.stdout);
    assert!(review_stdout.contains("Spec Linter : OK (0 errors)"));

    // `export --target all` writes AGENTS.md, CLAUDE.md, and docs/sdd/prompts/TASK-001..020.md.
    let export_out = okspec_bin()
        .env("OKSPEC_HOME", config_home.path())
        .args(["-C"])
        .arg(temp.path())
        .args(["export", "--target", "all"])
        .output()
        .expect("run export");
    assert!(
        export_out.status.success(),
        "export falló: {}",
        String::from_utf8_lossy(&export_out.stderr)
    );
    assert!(temp.path().join("AGENTS.md").exists());
    assert!(temp.path().join("CLAUDE.md").exists());
    assert!(temp.path().join("docs/sdd/prompts/TASK-001.md").exists());
    assert!(temp.path().join("docs/sdd/prompts/TASK-020.md").exists());
}

#[test]
fn cli_config_show_reset_and_model_help_work_offline() {
    let config_home = tempfile::tempdir().expect("tempdir config home");

    // `okspec config show` works cleanly even before config.toml exists on disk.
    let show_before = okspec_bin()
        .env("OKSPEC_HOME", config_home.path())
        .args(["config", "show"])
        .output()
        .expect("run config show");
    assert!(
        show_before.status.success(),
        "config show failed: {}",
        String::from_utf8_lossy(&show_before.stderr)
    );
    let show_stdout = String::from_utf8_lossy(&show_before.stdout);
    assert!(show_stdout.contains("okspec global configuration"));
    assert!(show_stdout.contains("Local-First Hybrid"));
    assert!(show_stdout.contains("ask_before_cloud"));

    // `okspec config reset --yes` writes a clean config.toml under OKSPEC_HOME.
    let reset_out = okspec_bin()
        .env("OKSPEC_HOME", config_home.path())
        .args(["config", "reset", "--yes"])
        .output()
        .expect("run config reset");
    assert!(
        reset_out.status.success(),
        "config reset failed: {}",
        String::from_utf8_lossy(&reset_out.stderr)
    );
    let saved_file = config_home.path().join("config.toml");
    assert!(saved_file.exists(), "config.toml must be written on reset");

    // `okspec config show` now reports saved on disk.
    let show_after = okspec_bin()
        .env("OKSPEC_HOME", config_home.path())
        .args(["config", "show"])
        .output()
        .expect("run config show after reset");
    assert!(show_after.status.success());
    assert!(String::from_utf8_lossy(&show_after.stdout).contains("saved on disk"));

    // `okspec model --help` and `okspec config --help` succeed cleanly.
    for sub in [["model", "--help"], ["config", "--help"]] {
        let out = okspec_bin()
            .env("OKSPEC_HOME", config_home.path())
            .args(sub)
            .output()
            .expect("run help");
        assert!(out.status.success(), "help failed for {sub:?}");
    }
}
