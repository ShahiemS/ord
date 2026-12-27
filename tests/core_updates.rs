#![cfg(unix)]

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

struct Fixture {
    root: PathBuf,
    target: String,
}

fn executable(path: &Path, content: &str) {
    fs::write(path, content).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
}

fn successful(command: &mut Command) {
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

impl Fixture {
    fn new(candidate_fails: bool) -> Option<Self> {
        let info = Command::new(env!("CARGO_BIN_EXE_ord-hosting-test"))
            .arg("--ord-release-info")
            .output()
            .unwrap();
        let info: Value = serde_json::from_slice(&info.stdout).unwrap();
        let target = info["target"].as_str().unwrap().to_owned();
        let installed = info["version"].as_str().unwrap();
        let current = semver::Version::parse(installed).unwrap();
        let next = format!("{}.{}.0", current.major, current.minor + 1);
        if !target.contains("darwin") && !target.contains("linux-musl") {
            return None;
        }
        let root = std::env::temp_dir().join(format!(
            "ord-update-test-{}-{:032x}",
            std::process::id(),
            rand::random::<u128>()
        ));
        fs::create_dir_all(root.join("tools")).unwrap();
        fs::create_dir_all(root.join("state/job")).unwrap();
        fs::set_permissions(root.join("state"), fs::Permissions::from_mode(0o700)).unwrap();
        fs::create_dir_all(root.join("assets")).unwrap();
        fs::create_dir_all(root.join("themes/custom")).unwrap();
        fs::create_dir_all(root.join("plugins/custom")).unwrap();
        fs::write(
            root.join("themes/custom/ord.toml"),
            format!("[theme]\nord_version = '={next}'\n"),
        )
        .unwrap();
        fs::write(
            root.join("plugins/custom/plugin.toml"),
            format!("[plugin]\nord_version = '={next}'\n"),
        )
        .unwrap();
        fs::write(
            root.join("content-sentinel"),
            "content, configuration and media must survive",
        )
        .unwrap();
        executable(
            &root.join("old-ord"),
            &format!(
                "#!/bin/sh\nprintf '%s' \"{installed}:$ORD_UPDATE_CHILD\" > \"$FIXTURE/health\"\necho $$ > \"$FIXTURE/server.pid\"\nexec sleep 120\n"
            ),
        );
        let body = if candidate_fails {
            "exit 1".into()
        } else {
            format!(
                "printf '%s' \"{next}:$ORD_UPDATE_CHILD\" > \"$FIXTURE/health\"\necho $$ > \"$FIXTURE/server.pid\"\nexec sleep 120"
            )
        };
        let binary = format!(
            "#!/bin/sh\nif [ \"$1\" = '--ord-release-info' ]; then\n  printf '%s' '{{\"protocol\":1,\"version\":\"{next}\",\"target\":\"{target}\"}}'\n  exit 0\nfi\n{body}\n"
        );
        fs::write(root.join(format!("assets/ord-{target}")), &binary).unwrap();
        let manifest = json!({"protocol":1, "version":next, "target":target, "from":format!("={installed}"), "binary_sha256":format!("{:x}", Sha256::digest(binary.as_bytes())), "min_mysql_major":8, "min_mariadb":"10.6.0", "min_os_major":1});
        fs::write(
            root.join(format!("assets/ord-{target}.json")),
            serde_json::to_vec(&manifest).unwrap(),
        )
        .unwrap();
        successful(
            Command::new("openssl")
                .args([
                    "genpkey",
                    "-algorithm",
                    "RSA",
                    "-pkeyopt",
                    "rsa_keygen_bits:2048",
                    "-out",
                ])
                .arg(root.join("private.pem")),
        );
        successful(
            Command::new("openssl")
                .arg("pkey")
                .arg("-in")
                .arg(root.join("private.pem"))
                .arg("-pubout")
                .arg("-out")
                .arg(root.join("public.pem")),
        );
        successful(
            Command::new("openssl")
                .args(["dgst", "-sha256", "-sign"])
                .arg(root.join("private.pem"))
                .arg("-out")
                .arg(root.join(format!("assets/ord-{target}.sig")))
                .arg(root.join(format!("assets/ord-{target}.json"))),
        );
        executable(
            &root.join("tools/curl"),
            r#"#!/usr/bin/env python3
import os, pathlib, shutil, sys
root = pathlib.Path(os.environ['FIXTURE'])
args = sys.argv[1:]
if '--version' in args:
    print('curl fixture')
    sys.exit(0)
url = next(arg for arg in args if arg.startswith(('https://', 'http://')))
if url.startswith('http://'):
    health = root / 'health'
    if not health.exists(): sys.exit(1)
    print(health.read_text(), end='')
else:
    shutil.copyfile(root / 'assets' / url.rsplit('/', 1)[1], args[args.index('--output') + 1])
"#,
        );
        executable(
            &root.join("tools/mysql"),
            r#"#!/usr/bin/env python3
import os, pathlib, sys
args = sys.argv[1:]
if '--version' in args:
    print('MariaDB fixture' if os.environ.get('MARIADB_FIXTURE') else 'mysql fixture')
elif '--execute' in args:
    if bool(os.environ.get('MARIADB_FIXTURE')) == ('--no-login-paths' in args): sys.exit(2)
    query = args[args.index('--execute') + 1]
    print(('10.6.28-MariaDB' if os.environ.get('MARIADB_FIXTURE') else '8.0.40') if query == 'SELECT VERSION()' else 'ord_users\tBASE TABLE\tInnoDB\t1024')
else:
    root = pathlib.Path(os.environ['FIXTURE'])
    if os.environ.get('FAIL_RESTORE') == 'yes': sys.exit(1)
    (root / 'restored.sql').write_text(sys.stdin.read())
"#,
        );
        executable(
            &root.join("tools/mysqldump"),
            r#"#!/bin/sh
if [ "$1" = '--version' ]; then
    if [ -n "$MARIADB_FIXTURE" ]; then echo 'MariaDB dump fixture'; else echo 'mysqldump fixture'; fi
    exit 0
fi
for arg in "$@"; do
    case "$arg" in
        --connect-timeout=*) exit 7 ;;
        --no-login-paths) if [ -n "$MARIADB_FIXTURE" ]; then exit 7; fi ;;
    esac
done
echo 'DATABASE BACKUP'
"#,
        );
        executable(
            &root.join("tools/df"),
            "#!/bin/sh\nprintf '%s\\n' 'Filesystem 1024-blocks Used Available Capacity Mounted on' 'fixture 999999999 0 999999999 0% /'\n",
        );
        let assets: Vec<Value> = ["", ".json", ".sig"].into_iter().map(|extension| {
            let name = format!("ord-{target}{extension}");
            json!({"name":name, "state":"uploaded", "size":1, "browser_download_url":format!("https://github.com/test/ord/releases/download/v{next}/{name}")})
        }).collect();
        let status = json!({"phase":"queued", "message":"test", "last_checked":0, "release":{"version":next, "tag":format!("v{next}"), "published_at":"2026-01-01T00:00:00Z", "notes":"test", "assets":assets}, "job":root.join("state/job")});
        fs::write(
            root.join("state/status.json"),
            serde_json::to_vec(&status).unwrap(),
        )
        .unwrap();
        Some(Self { root, target })
    }

    fn worker(&self) -> Command {
        self.command("--ord-updater")
    }

    fn command(&self, argument: &str) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_ord-hosting-test"));
        if !argument.is_empty() {
            command.arg(argument);
        }
        command
            .current_dir(&self.root)
            .env(
                "PATH",
                format!(
                    "{}:{}",
                    self.root.join("tools").display(),
                    std::env::var("PATH").unwrap()
                ),
            )
            .env("FIXTURE", &self.root)
            .env_remove("ORD_UPDATE_MODE")
            .env("TABLE_PREFIX", "ord_")
            .env("ORD_UPDATE_REPOSITORY", "test/ord")
            .env("ORD_UPDATE_PUBLIC_KEY", self.root.join("public.pem"))
            .env("ORD_UPDATES_DIR", self.root.join("state"))
            .env("ORD_RUNNING_EXECUTABLE", self.root.join("old-ord"))
            .env("ORD_THEMES_DIR", self.root.join("themes"))
            .env("ORD_PLUGINS_DIR", self.root.join("plugins"))
            .env(
                "DATABASE_URL",
                "mysql://fixture:unused@127.0.0.1:1/ord_fixture",
            )
            .env("BIND_ADDRESS", "127.0.0.1:18765")
            .env("ORD_UPDATE_HEALTH_SECONDS", "10")
            .env_remove("ORD_UPDATE_CHILD");
        command
    }

    fn status(&self) -> Value {
        serde_json::from_slice(&fs::read(self.root.join("state/status.json")).unwrap()).unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if let Ok(pid) = fs::read_to_string(self.root.join("server.pid")) {
            let _ = Command::new("kill")
                .arg(pid.trim())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn signed_update_preserves_files_and_retains_recovery_data() {
    let Some(fixture) = Fixture::new(false) else {
        return;
    };
    successful(&mut fixture.worker());
    assert_eq!(fixture.status()["phase"], "complete");
    assert!(!fixture.root.join("state/maintenance").exists());
    assert!(fixture.root.join("state/job/previous-binary").exists());
    assert!(
        !fs::read_to_string(fixture.root.join("state/job/recovery.json"))
            .unwrap()
            .contains("unused")
    );
    assert_eq!(
        fs::read_to_string(fixture.root.join("state/job/database.sql")).unwrap(),
        "DATABASE BACKUP\n"
    );
    assert_eq!(
        fs::read_to_string(fixture.root.join("content-sentinel")).unwrap(),
        "content, configuration and media must survive"
    );
    assert!(fixture.root.join("themes/custom/ord.toml").exists());
    assert!(fixture.root.join("plugins/custom/plugin.toml").exists());
}

#[test]
fn failed_startup_restores_binary_and_database() {
    let Some(fixture) = Fixture::new(true) else {
        return;
    };
    let previous = fs::read(fixture.root.join("old-ord")).unwrap();
    successful(&mut fixture.worker());
    assert_eq!(fixture.status()["phase"], "rolled_back");
    assert_eq!(fs::read(fixture.root.join("old-ord")).unwrap(), previous);
    assert_eq!(
        fs::read_to_string(fixture.root.join("restored.sql")).unwrap(),
        "DATABASE BACKUP\n"
    );
    assert!(!fixture.root.join("state/maintenance").exists());
}

#[test]
fn failed_database_recovery_retains_maintenance_and_backups() {
    let Some(fixture) = Fixture::new(true) else {
        return;
    };
    let output = fixture
        .worker()
        .env("FAIL_RESTORE", "yes")
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert_eq!(fixture.status()["phase"], "recovery_required");
    assert!(fixture.root.join("state/maintenance").exists());
    assert!(fixture.root.join("state/job/database.sql").exists());
    let wrong_database = fixture
        .command("--ord-update-recover")
        .env(
            "DATABASE_URL",
            "mysql://fixture:unused@127.0.0.1:1/wrong_database",
        )
        .output()
        .unwrap();
    assert!(!wrong_database.status.success());
    assert!(fixture.root.join("state/maintenance").exists());
    assert!(!fixture.root.join("restored.sql").exists());
    successful(&mut fixture.command("--ord-update-recover"));
    assert_eq!(fixture.status()["phase"], "rolled_back");
    assert!(!fixture.root.join("state/maintenance").exists());
}

#[test]
fn startup_marks_an_interrupted_premaintenance_update_as_failed() {
    let Some(fixture) = Fixture::new(false) else {
        return;
    };
    let output = fixture
        .command("")
        .env("DATABASE_URL", "not-a-database-url")
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert_eq!(fixture.status()["phase"], "failed");
    assert!(
        fixture.status()["message"]
            .as_str()
            .unwrap()
            .contains("interrupted")
    );
    assert!(!fixture.root.join("state/maintenance").exists());
    assert!(!fixture.root.join("state/job/database.sql").exists());
}

#[test]
fn concurrent_updater_cannot_acquire_the_process_lock() {
    let Some(fixture) = Fixture::new(false) else {
        return;
    };
    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(fixture.root.join("state/update.lock"))
        .unwrap();
    lock.try_lock().unwrap();
    assert!(!fixture.worker().output().unwrap().status.success());
    assert!(!fixture.root.join("state/maintenance").exists());
    assert!(!fixture.root.join("state/job/database.sql").exists());
}

#[test]
fn tampered_binary_is_rejected_before_maintenance_or_backup() {
    let Some(fixture) = Fixture::new(false) else {
        return;
    };
    fs::write(
        fixture.root.join(format!("assets/ord-{}", fixture.target)),
        "tampered",
    )
    .unwrap();
    assert!(!fixture.worker().output().unwrap().status.success());
    assert_eq!(fixture.status()["phase"], "failed");
    assert!(!fixture.root.join("state/maintenance").exists());
    assert!(!fixture.root.join("state/job/database.sql").exists());
}

#[test]
fn invalid_signature_and_missing_compatibility_fail_closed() {
    let Some(fixture) = Fixture::new(false) else {
        return;
    };
    fs::write(
        fixture
            .root
            .join(format!("assets/ord-{}.json", fixture.target)),
        "{}",
    )
    .unwrap();
    assert!(!fixture.worker().output().unwrap().status.success());
    assert!(
        fixture.status()["message"]
            .as_str()
            .unwrap()
            .contains("signature")
    );
    assert!(!fixture.root.join("state/maintenance").exists());
    let Some(fixture) = Fixture::new(false) else {
        return;
    };
    fs::remove_file(fixture.root.join("themes/custom/ord.toml")).unwrap();
    assert!(!fixture.worker().output().unwrap().status.success());
    assert!(
        fixture.status()["message"]
            .as_str()
            .unwrap()
            .contains("Compatibility")
    );
}

#[test]
fn mariadb_uses_supported_client_flags() {
    let Some(fixture) = Fixture::new(false) else {
        return;
    };
    successful(fixture.worker().env("MARIADB_FIXTURE", "1"));
    assert_eq!(fixture.status()["phase"], "complete");
}
