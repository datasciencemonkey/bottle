//! R5 after a CLI upgrade: the verified CLI path goes away while Bottle runs.
//!
//! Homebrew links `/opt/homebrew/bin/databricks` to `Cellar/databricks/<version>/bin/databricks`.
//! The launch check stores the canonical (Cellar) path. `brew upgrade` deletes the old version
//! folder, so the stored path no longer exists. R5 must resolve the CLI again and not fail every
//! Genie question until the app restarts.

use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use cli_runner::{Env, Fs, ProcOutput, Process};
use mog_core::cli_runner::{CliPolicy, CliRunner, DatabricksCliRunner};

fn link() -> PathBuf {
    PathBuf::from("/opt/homebrew/bin/databricks")
}

fn cellar(version: &str) -> PathBuf {
    PathBuf::from(format!(
        "/opt/homebrew/Cellar/databricks/{version}/bin/databricks"
    ))
}

/// The installed Homebrew version. Change it to simulate `brew upgrade`.
#[derive(Clone)]
struct BrewFs {
    version: Arc<Mutex<String>>,
}

impl BrewFs {
    fn current(&self) -> PathBuf {
        cellar(&self.version.lock().unwrap())
    }
}

impl Fs for BrewFs {
    fn is_file(&self, path: &Path) -> bool {
        // An empty version means the CLI is uninstalled.
        !self.version.lock().unwrap().is_empty() && (path == link() || path == self.current())
    }
    fn canonicalize(&self, path: &Path) -> io::Result<PathBuf> {
        if path == link() {
            Ok(self.current())
        } else {
            Ok(path.to_path_buf())
        }
    }
    fn unix_mode(&self, path: &Path) -> Option<u32> {
        // A version folder named "world-writable" is writable by every user (W-02b).
        if path.starts_with("/opt/homebrew/Cellar/databricks/world-writable") {
            Some(0o777)
        } else {
            Some(0o755)
        }
    }
}

#[derive(Clone)]
struct PlainEnv;

impl Env for PlainEnv {
    fn var(&self, name: &str) -> Option<OsString> {
        self.vars()
            .into_iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v)
    }
    fn vars(&self) -> Vec<(OsString, OsString)> {
        vec![
            ("PATH".into(), "/opt/homebrew/bin".into()),
            ("HOME".into(), "/Users/someone".into()),
        ]
    }
    fn temp_dir(&self) -> PathBuf {
        PathBuf::from("/var/fake-temp")
    }
}

/// Records the program of every child. `--version` prints 1.31.0, anything else prints `{}`.
#[derive(Clone, Default)]
struct RecordingCli {
    programs: Arc<Mutex<Vec<PathBuf>>>,
}

impl Process for RecordingCli {
    fn run(
        &self,
        program: &Path,
        args: &[OsString],
        _env: &[(OsString, OsString)],
    ) -> io::Result<ProcOutput> {
        self.programs.lock().unwrap().push(program.to_path_buf());
        let stdout = if args.first().is_some_and(|a| a == "--version") {
            b"Databricks CLI v1.31.0\n".to_vec()
        } else {
            b"{}".to_vec()
        };
        Ok(ProcOutput {
            code: Some(0),
            stdout,
            stderr: Vec::new(),
        })
    }
}

#[test]
fn r5_resolves_the_cli_again_after_brew_upgrade_removes_the_verified_path() {
    let fs = BrewFs {
        version: Arc::new(Mutex::new("1.30.0".into())),
    };
    let cli = RecordingCli::default();
    let r5 = DatabricksCliRunner::new(fs.clone(), PlainEnv, cli.clone(), CliPolicy::default());

    r5.run_json(&["current-user", "me"]).unwrap();
    assert_eq!(cli.programs.lock().unwrap().last(), Some(&cellar("1.30.0")));

    // brew upgrade: 1.30.0 is deleted, the link now points at 1.31.0.
    *fs.version.lock().unwrap() = "1.31.0".into();

    r5.run_json(&["current-user", "me"])
        .expect("R5 must find the upgraded CLI, not fail with cli_missing");
    assert_eq!(cli.programs.lock().unwrap().last(), Some(&cellar("1.31.0")));
    assert_eq!(
        r5.status().path,
        Some(cellar("1.31.0")),
        "Settings shows the new CLI"
    );
}

#[test]
fn r5_auth_token_works_after_brew_upgrade() {
    let fs = BrewFs {
        version: Arc::new(Mutex::new("1.30.0".into())),
    };
    let cli = RecordingCli::default();
    let r5 = DatabricksCliRunner::new(fs.clone(), PlainEnv, cli.clone(), CliPolicy::default());
    drop(r5.run_auth_token("p").unwrap());
    *fs.version.lock().unwrap() = "1.31.0".into();
    drop(
        r5.run_auth_token("p")
            .expect("the token for Ask Genie must still come back after an upgrade"),
    );
    assert_eq!(cli.programs.lock().unwrap().last(), Some(&cellar("1.31.0")));
}

#[test]
fn r5_still_reports_cli_missing_when_the_cli_is_really_gone() {
    let fs = BrewFs {
        version: Arc::new(Mutex::new("1.30.0".into())),
    };
    let r5 = DatabricksCliRunner::new(
        fs.clone(),
        PlainEnv,
        RecordingCli::default(),
        CliPolicy::default(),
    );
    r5.run_json(&["current-user", "me"]).unwrap();
    // brew uninstall: no CLI anywhere.
    fs.version.lock().unwrap().clear();
    let err = r5.run_json(&["current-user", "me"]).unwrap_err();
    assert!(
        format!("{err:?}").contains("cli_missing"),
        "a CLI that is really gone is still cli_missing: {err:?}"
    );
}

#[test]
fn r5_vets_the_re_resolved_cli_like_the_launch_check() {
    let fs = BrewFs {
        version: Arc::new(Mutex::new("1.30.0".into())),
    };
    let r5 = DatabricksCliRunner::new(
        fs.clone(),
        PlainEnv,
        RecordingCli::default(),
        CliPolicy::default(),
    );
    r5.run_json(&["current-user", "me"]).unwrap();
    // The link now points at a CLI in a folder every user can write to.
    *fs.version.lock().unwrap() = "world-writable".into();
    let err = r5.run_json(&["current-user", "me"]).unwrap_err();
    assert!(
        format!("{err:?}").contains("cli_unsafe_path"),
        "the retry runs the W-02b location check: {err:?}"
    );
}
