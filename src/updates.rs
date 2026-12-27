use percent_encoding::percent_decode_str;
use semver::{Version, VersionReq};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    env,
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::OnceLock,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
pub const TARGET: &str = env!("ORD_BUILD_TARGET");
const DEFAULT_REPOSITORY: &str = "ShahiemS/ord";
const RELEASE_KEYS: &[&str] = &[include_str!("../release-public.pem")];
type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
pub static SHUTDOWN: OnceLock<tokio::sync::Notify> = OnceLock::new();

pub fn directory() -> PathBuf {
    env::var_os("ORD_UPDATES_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(".ord-updates"))
}

fn private_directory(path: &Path) -> Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(path)?;
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_dir() || metadata.file_type().is_symlink() {
        return Err("The update directory must be a real private directory, not a symlink".into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o077 != 0 {
            return Err("The update directory must have private permissions (0700); existing directory permissions were not changed".into());
        }
    }
    Ok(())
}

fn atomic_json(path: &Path, value: &impl Serialize) -> Result<()> {
    let temporary = path.with_extension("tmp");
    let mut file = File::create(&temporary)?;
    file.write_all(&serde_json::to_vec_pretty(value)?)?;
    file.sync_all()?;
    fs::rename(temporary, path)?;
    File::open(path.parent().ok_or("Missing parent")?)?.sync_all()?;
    Ok(())
}

fn durable_write(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut file = File::create(path)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    File::open(path.parent().ok_or("Missing parent")?)?.sync_all()?;
    Ok(())
}

fn lock(name: &str) -> Result<File> {
    private_directory(&directory())?;
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(directory().join(name))?;
    file.try_lock()
        .map_err(|_| "Another Ord process or update owns the lock")?;
    Ok(file)
}

pub fn maintenance() -> bool {
    directory().join("maintenance").exists()
}

pub fn probe_token() -> Option<String> {
    if let Ok(token) = env::var("ORD_UPDATE_CHILD")
        && !token.is_empty()
    {
        return Some(token);
    }
    fs::read_to_string(directory().join("probe"))
        .ok()
        .filter(|t| !t.is_empty())
}

pub fn startup_lock() -> Result<Option<File>> {
    let runtime = lock("runtime.lock")?;
    if maintenance() {
        let expected = fs::read_to_string(directory().join("probe")).map_err(
            |_| "An update requires recovery; inspect .ord-updates/status.json before restarting",
        )?;
        if let Ok(token) = env::var("ORD_UPDATE_CHILD")
            && token != expected
        {
            return Err("Stale update credentials; remove ORD_UPDATE_CHILD or run recovery".into());
        }
    }
    if !maintenance()
        && let Ok(_update) = lock("update.lock")
    {
        let mut status = status();
        if matches!(status.phase.as_str(), "queued" | "downloading") {
            phase(
                &mut status,
                "failed",
                "The previous update was interrupted before installation. No binary or database recovery is needed; check for updates again.",
            )?;
        }
    }
    Ok(Some(runtime))
}

pub fn health_probe(headers: &axum::http::HeaderMap) -> bool {
    probe_token().is_some_and(|token| {
        headers
            .get("x-ord-update-probe")
            .and_then(|h| h.to_str().ok())
            == Some(token.as_str())
    })
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct Status {
    pub phase: String,
    pub message: String,
    pub last_checked: Option<u64>,
    pub release: Option<Release>,
    pub job: Option<PathBuf>,
    #[serde(default)]
    pub error: Option<String>,
}

pub fn status() -> Status {
    fs::read(directory().join("status.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_else(|| Status {
            phase: "idle".into(),
            message: "No updates checked yet.".into(),
            ..Status::default()
        })
}

fn save(status: &Status) -> Result<()> {
    atomic_json(&directory().join("status.json"), status)
}
fn phase(status: &mut Status, phase: &str, message: &str) -> Result<()> {
    status.phase = phase.into();
    status.message = message.into();
    save(status)
}
pub fn active(status: &Status) -> bool {
    !matches!(
        status.phase.as_str(),
        "idle" | "checked" | "complete" | "failed" | "rolled_back"
    )
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Release {
    pub version: String,
    pub notes: String,
    pub published_at: String,
    pub tag: String,
    pub assets: Vec<Asset>,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Asset {
    pub name: String,
    pub browser_download_url: String,
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub size: u64,
}
#[derive(Deserialize)]
struct GithubRelease {
    tag_name: String,
    body: Option<String>,
    published_at: Option<String>,
    draft: bool,
    prerelease: bool,
    assets: Vec<Asset>,
}

fn repository() -> Result<String> {
    let repository =
        env::var("ORD_UPDATE_REPOSITORY").unwrap_or_else(|_| DEFAULT_REPOSITORY.into());
    let repository = repository.trim();
    if repository.is_empty() {
        return Err("Set ORD_UPDATE_REPOSITORY in .env to the GitHub project that publishes Ord releases (for example owner/repository)".into());
    }
    let parts: Vec<_> = repository.split('/').collect();
    if parts.len() != 2
        || parts.iter().any(|p| {
            p.is_empty()
                || p.starts_with('.')
                || !p
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        })
    {
        return Err("Invalid GitHub repository".into());
    }
    Ok(repository.to_string())
}

fn curl(url: &str) -> Command {
    let mut command = Command::new("curl");
    command.args([
        "--disable",
        "--fail",
        "--silent",
        "--show-error",
        "--location",
        "--proto",
        "=https",
        "--proto-redir",
        "=https",
        "--connect-timeout",
        "10",
        "--max-time",
        "300",
        "--max-redirs",
        "5",
        "--user-agent",
        "Ord-updater/1",
        url,
    ]);
    command
}

fn stop(child: &mut Child) -> Result<()> {
    if child.try_wait()?.is_none()
        && let Err(error) = child.kill()
        && child.try_wait()?.is_none()
    {
        return Err(error.into());
    }
    child.wait()?;
    Ok(())
}

fn wait(child: &mut Child, timeout: Duration) -> Result<std::process::ExitStatus> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status);
        }
        if Instant::now() >= deadline {
            stop(child)?;
            return Err("External command exceeded its deadline".into());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn output(mut command: Command) -> Result<Vec<u8>> {
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let stdout = child.stdout.take().ok_or("Missing command stdout")?;
    let stderr = child.stderr.take().ok_or("Missing command stderr")?;
    let reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        stdout
            .take(2 * 1024 * 1024)
            .read_to_end(&mut bytes)
            .map(|_| bytes)
    });
    let errors = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        stderr.take(65536).read_to_end(&mut bytes).map(|_| bytes)
    });
    let status = wait(&mut child, Duration::from_secs(310));
    let bytes = reader
        .join()
        .map_err(|_| "Command stdout reader failed")??;
    let _ = errors.join();
    if !status?.success() {
        return Err(
            "Required external command failed; see updater log or check tools/configuration".into(),
        );
    }
    Ok(bytes)
}

pub fn newer(version: &str) -> bool {
    Version::parse(version)
        .is_ok_and(|v| v.pre.is_empty() && v > Version::parse(VERSION).expect("Cargo version"))
}

pub fn check() -> Result<Status> {
    let _lock = lock("update.lock")?;
    let mut status = status();
    if active(&status) || maintenance() {
        return Err("An update is in progress or requires recovery".into());
    }
    status.error = None;
    let result = (|| -> Result<Release> {
        let url = format!(
            "https://api.github.com/repos/{}/releases?per_page=25",
            repository()?
        );
        let mut command = curl(&url);
        command.args([
            "--max-filesize",
            "1048576",
            "--header",
            "Accept: application/vnd.github+json",
            "--header",
            "X-GitHub-Api-Version: 2022-11-28",
        ]);
        let releases: Vec<GithubRelease> = serde_json::from_slice(&output(command)?)?;
        let mut best: Option<(Version, GithubRelease)> = None;
        for release in releases {
            let version = release
                .tag_name
                .strip_prefix('v')
                .unwrap_or(&release.tag_name);
            let Ok(parsed) = Version::parse(version) else {
                continue;
            };
            if release.draft
                || release.prerelease
                || !parsed.pre.is_empty()
                || !parsed.build.is_empty()
            {
                continue;
            }
            if best.as_ref().is_none_or(|(v, _)| parsed > *v) {
                best = Some((parsed, release));
            }
        }
        let (_, release) = best.ok_or("No stable releases published yet — nothing to update to")?;
        let version = release
            .tag_name
            .strip_prefix('v')
            .unwrap_or(&release.tag_name);
        Ok(Release {
            version: version.into(),
            tag: release.tag_name,
            notes: release.body.unwrap_or_default(),
            published_at: release.published_at.ok_or("Release is unpublished")?,
            assets: release.assets,
        })
    })();
    status.last_checked = Some(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs());
    match result {
        Ok(release) => {
            status.release = Some(release);
            phase(&mut status, "checked", "Update check completed.")?;
            Ok(status)
        }
        Err(error) => {
            status.release = None;
            phase(&mut status, "failed", &error.to_string())?;
            Err(error)
        }
    }
}

#[derive(Deserialize, Serialize)]
struct Manifest {
    protocol: u32,
    version: String,
    target: String,
    from: String,
    binary_sha256: String,
    min_mysql_major: u32,
    min_mariadb: String,
    min_os_major: u32,
}

fn validate_manifest(manifest: &Manifest, release: &Release) -> Result<()> {
    if manifest.protocol != 1
        || manifest.version != release.version
        || manifest.target != TARGET
        || !newer(&manifest.version)
        || !VersionReq::parse(&manifest.from)?.matches(&Version::parse(VERSION)?)
        || manifest.binary_sha256.len() != 64
        || !manifest
            .binary_sha256
            .bytes()
            .all(|b| b.is_ascii_hexdigit())
        || !(8..=9).contains(&manifest.min_mysql_major)
        || Version::parse(&manifest.min_mariadb).is_err()
    {
        return Err("Release manifest is incompatible with this installation".into());
    }
    Ok(())
}

fn compatibility(target: &Version) -> Result<()> {
    for (root, filename, section) in [
        (
            env::var("ORD_PLUGINS_DIR").unwrap_or_else(|_| "plugins".into()),
            "plugin.toml",
            "plugin",
        ),
        (
            env::var("ORD_THEMES_DIR").unwrap_or_else(|_| "themes".into()),
            "ord.toml",
            "theme",
        ),
    ] {
        if !Path::new(&root).exists() {
            continue;
        }
        for entry in fs::read_dir(&root)? {
            let entry = entry?;
            if entry.file_type()?.is_symlink() {
                return Err(
                    "Symlinked extensions require manual compatibility review and manual updates"
                        .into(),
                );
            }
            if !entry.file_type()?.is_dir() {
                continue;
            }
            let path = entry.path().join(filename);
            let text = fs::read_to_string(&path)
                .map_err(|_| format!("Compatibility must be declared in {}", path.display()))?;
            let value: toml::Value = toml::from_str(&text)?;
            let meta = value
                .get(section)
                .ok_or("Missing compatibility metadata section")?;
            let requirement = meta
                .get("ord_version")
                .and_then(|v| v.as_str())
                .ok_or_else(|| {
                    format!(
                        "Declare {section}.ord_version in {} (explicit supported SemVer range)",
                        path.display()
                    )
                })?;
            let minimum = meta
                .get("min_ord_version")
                .and_then(|v| v.as_str())
                .filter(|v| !v.is_empty());
            if !VersionReq::parse(requirement)?.matches(target)
                || minimum
                    .map(Version::parse)
                    .transpose()?
                    .is_some_and(|minimum| *target < minimum)
            {
                return Err(format!("{} does not support Ord {target}", path.display()).into());
            }
        }
    }
    Ok(())
}

pub fn configuration() -> Result<()> {
    if !cfg!(unix)
        || ![
            "x86_64-unknown-linux-musl",
            "aarch64-unknown-linux-musl",
            "x86_64-apple-darwin",
            "aarch64-apple-darwin",
        ]
        .contains(&TARGET)
    {
        return Err(
            "In-app updates only work with Ord release builds on macOS and Linux. Update this installation with your deployment tools instead.".into(),
        );
    }
    if env::var("ORD_UPDATE_MODE").as_deref() == Ok("disabled") {
        return Err("In-app updates are disabled on this installation (ORD_UPDATE_MODE=disabled). Update Ord through your hosting provider or deployment tools instead.".into());
    }
    table_prefix()?;
    repository()?;
    probe_address()?;
    if let Some(key) = env::var_os("ORD_UPDATE_PUBLIC_KEY") {
        File::open(key)
            .map_err(|_| "ORD_UPDATE_PUBLIC_KEY points to a file that cannot be read")?;
    }
    database_command("mysql")?;
    Ok(())
}

pub fn requirements() -> Result<()> {
    configuration()?;
    for (tool, argument) in [("curl", "--version"), ("openssl", "version")] {
        let mut command = Command::new(tool);
        command.arg(argument);
        output(command)?;
    }
    database_tools()?;
    let executable = env::current_exe()?;
    if fs::symlink_metadata(&executable)?.file_type().is_symlink()
        || !fs::metadata(&executable)?.is_file()
    {
        return Err("Executable must be a regular file".into());
    }
    if fs::metadata(&executable)?.permissions().readonly() {
        return Err("Executable is read-only".into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if fs::metadata(&executable)?.permissions().mode() & 0o6000 != 0 {
            return Err("Setuid/setgid executable deployments require manual updates".into());
        }
    }
    let probe = executable.with_file_name(format!(".ord-write-test-{}", std::process::id()));
    let file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&probe)?;
    drop(file);
    fs::remove_file(probe)?;
    Ok(())
}

pub async fn begin() -> Result<()> {
    tokio::task::spawn_blocking(requirements).await??;
    let guard = lock("update.lock")?;
    let mut status = status();
    if active(&status) || maintenance() {
        return Err("An update is in progress or requires recovery".into());
    }
    let release = status.release.as_ref().ok_or("Check for updates first")?;
    if !newer(&release.version) {
        return Err("No newer stable release is available".into());
    }
    release_files(release)?;
    extension_support(release)?;
    let job = fs::canonicalize(directory())?.join(format!(
        "update-{}-{}",
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos(),
        std::process::id()
    ));
    private_directory(&job)?;
    fs::copy(env::current_exe()?, job.join("updater"))?;
    status.job = Some(job.clone());
    status.error = None;
    let mut command = tokio::process::Command::new(job.join("updater"));
    command
        .arg("--ord-updater")
        .env("ORD_RUNNING_EXECUTABLE", env::current_exe()?)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(File::create(job.join("updater.log"))?);
    #[cfg(unix)]
    command.process_group(0);
    phase(&mut status, "queued", "Starting separate updater process.")?;
    drop(guard);
    let child = command.spawn();
    match child {
        Ok(mut child) => {
            use tokio::io::{AsyncBufReadExt, BufReader};
            let stdout = child.stdout.take().ok_or("Missing updater control pipe")?;
            tokio::spawn(async move {
                let mut lines = BufReader::new(stdout).lines();
                if let Ok(Some(line)) = lines.next_line().await
                    && line == "STOP"
                {
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    SHUTDOWN.get_or_init(tokio::sync::Notify::new).notify_one();
                }
                let _ = child.wait().await;
                if !maintenance()
                    && let Ok(_guard) = lock("update.lock")
                {
                    let mut status = self::status();
                    if status.job.as_ref() == Some(&job) && active(&status) {
                        let _ = phase(
                            &mut status,
                            "failed",
                            "Updater exited unexpectedly before installation. The running binary and database were not changed.",
                        );
                    }
                }
            });
            Ok(())
        }
        Err(error) => {
            phase(
                &mut status,
                "failed",
                "Could not start separate updater process.",
            )?;
            Err(error.into())
        }
    }
}

pub fn extension_support(release: &Release) -> Result<()> {
    compatibility(&Version::parse(&release.version)?)
}

pub fn release_files(release: &Release) -> Result<()> {
    for suffix in [".json", ".sig", ""] {
        asset_url(release, &format!("ord-{TARGET}{suffix}"))?;
    }
    Ok(())
}

fn asset_url<'a>(release: &'a Release, name: &str) -> Result<&'a str> {
    let asset = release
        .assets
        .iter()
        .find(|a| a.name == name)
        .ok_or_else(|| format!("Release is missing {name}"))?;
    let expected = format!(
        "https://github.com/{}/releases/download/{}/{}",
        repository()?,
        release.tag,
        name
    );
    if asset.state != "uploaded" || asset.size == 0 {
        return Err(format!("Release file {name} is not ready").into());
    }
    if asset.browser_download_url != expected {
        return Err("Unexpected release asset URL".into());
    }
    Ok(&asset.browser_download_url)
}

fn download(release: &Release, name: &str, path: &Path, limit: u64) -> Result<()> {
    let mut command = curl(asset_url(release, name)?);
    command
        .arg("--max-filesize")
        .arg(limit.to_string())
        .arg("--output")
        .arg(path);
    output(command)?;
    if fs::metadata(path)?.len() > limit {
        return Err("Release asset exceeds size limit".into());
    }
    Ok(())
}

fn database_identity() -> Result<String> {
    let mut url = url::Url::parse(&env::var("DATABASE_URL")?)?;
    url.set_password(None).map_err(|_| "Invalid database URL")?;
    Ok(url.to_string())
}

fn database_command(tool: &str) -> Result<Command> {
    database_connection(tool, true)
}

fn database_connection(tool: &str, select_database: bool) -> Result<Command> {
    let url = url::Url::parse(&env::var("DATABASE_URL")?)?;
    if url.scheme() != "mysql" || url.query().is_some() || url.fragment().is_some() {
        return Err("Updater requires a plain mysql:// URL without query options; TLS/socket overrides are not supported by this MVP".into());
    }
    let decode = |value: &str| -> Result<String> {
        let text = percent_decode_str(value).decode_utf8()?.into_owned();
        if text.contains(['\n', '\r', '\0']) {
            return Err("Invalid database connection value".into());
        }
        Ok(text)
    };
    let database = decode(url.path().trim_start_matches('/'))?;
    if database.is_empty() || database.starts_with('-') || database.contains('/') {
        return Err("Invalid dedicated database name".into());
    }
    if url.username().is_empty() {
        return Err("Updater requires an explicit database username".into());
    }
    let mut command = Command::new(tool);
    // MariaDB clients do not implement MySQL's login-path file or its opt-out.
    // Keep --no-defaults first and preserve the MySQL opt-out for MySQL binaries.
    let mut identify = Command::new(tool);
    identify.arg("--version");
    let banner = output(identify)?;
    command.arg("--no-defaults");
    if !String::from_utf8_lossy(&banner)
        .to_ascii_lowercase()
        .contains("mariadb")
    {
        command.arg("--no-login-paths");
    }
    // Dump clients reject --connect-timeout. The backup process has its own deadline.
    if matches!(tool, "mysql" | "mariadb") {
        command.arg("--connect-timeout=10");
    }
    command.args([
        "--default-character-set=utf8mb4",
        "--protocol=TCP",
        "--host",
        url.host_str().ok_or("Missing database host")?,
        "--port",
        &url.port().unwrap_or(3306).to_string(),
        "--user",
        &decode(url.username())?,
    ]);
    command.env("MYSQL_PWD", decode(url.password().unwrap_or_default())?);
    if select_database {
        command.arg(database);
    }
    Ok(command)
}

fn table_prefix() -> Result<String> {
    let prefix = env::var("TABLE_PREFIX").unwrap_or_default();
    if prefix.is_empty() && env::var("ORD_UPDATE_DEDICATED_DATABASE").as_deref() != Ok("true") {
        return Err("Updates protect shared databases by only touching tables that match TABLE_PREFIX, but no TABLE_PREFIX is configured. Set TABLE_PREFIX in .env to match this installation, or add ORD_UPDATE_DEDICATED_DATABASE=true if this database is used by Ord alone".into());
    }
    Ok(prefix)
}

fn database_tools() -> Result<(&'static str, &'static str)> {
    for (client, dump) in [("mysql", "mysqldump"), ("mariadb", "mariadb-dump")] {
        if Command::new(client)
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success())
            && Command::new(dump)
                .arg("--version")
                .output()
                .is_ok_and(|o| o.status.success())
        {
            return Ok((client, dump));
        }
    }
    Err("Updates need the MySQL or MariaDB command line tools (client and dump) on PATH".into())
}

#[derive(Clone, Copy)]
enum Engine {
    Mysql,
    Mariadb,
}

fn database_engine(client: &str) -> Result<(Engine, Version)> {
    let mut command = database_command(client)?;
    command.args([
        "--batch",
        "--skip-column-names",
        "--execute",
        "SELECT VERSION()",
    ]);
    let text = String::from_utf8(output(command)?)?;
    let text = text.trim().strip_prefix("5.5.5-").unwrap_or(text.trim());
    let number: String = text
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.')
        .collect();
    let version = Version::parse(number.trim_end_matches('.'))
        .map_err(|_| "Unrecognized database server version")?;
    Ok((
        if text.to_ascii_lowercase().contains("mariadb") {
            Engine::Mariadb
        } else {
            Engine::Mysql
        },
        version,
    ))
}

struct OrdObject {
    name: String,
    view: bool,
    bytes: u64,
    innodb: bool,
}

fn ord_objects(client: &str, prefix: &str) -> Result<Vec<OrdObject>> {
    let mut command = database_command(client)?;
    command.args([
        "--batch",
        "--skip-column-names",
        "--execute",
        "SELECT TABLE_NAME, TABLE_TYPE, COALESCE(ENGINE, ''), COALESCE(DATA_LENGTH, 0) + COALESCE(INDEX_LENGTH, 0) FROM information_schema.TABLES WHERE TABLE_SCHEMA = DATABASE() AND TABLE_TYPE IN ('BASE TABLE', 'VIEW') ORDER BY TABLE_NAME",
    ]);
    let text = String::from_utf8(output(command)?)?;
    let mut objects = Vec::new();
    for line in text.lines() {
        let mut parts = line.split('\t');
        let (Some(name), Some(kind), Some(engine), Some(bytes)) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return Err("Could not list database tables for a scoped backup".into());
        };
        if !name.starts_with(prefix) {
            continue;
        }
        objects.push(OrdObject {
            name: name.into(),
            view: kind == "VIEW",
            bytes: bytes.parse().unwrap_or(0),
            innodb: engine == "InnoDB",
        });
    }
    Ok(objects)
}

fn available_space(path: &Path) -> Result<u64> {
    let mut command = Command::new("df");
    command.arg("-Pk").arg(path);
    let text = String::from_utf8(output(command)?)?;
    text.lines()
        .last()
        .and_then(|line| line.split_whitespace().nth(3))
        .and_then(|value| value.parse::<u64>().ok())
        .and_then(|value| value.checked_mul(1024))
        .ok_or_else(|| "Could not determine free disk space".into())
}

fn storage_requirements(job: &Path) -> Result<()> {
    let prefix = table_prefix()?;
    let (client, _) = database_tools()?;
    let objects = ord_objects(client, &prefix)?;
    if objects.iter().any(|o| !o.view && !o.innodb) {
        return Err("Safe backups require all Ord tables to use the InnoDB engine".into());
    }
    let bytes: u64 = objects.iter().map(|o| o.bytes).sum();
    let required = bytes.saturating_mul(4).saturating_add(1024 * 1024 * 1024);
    let executable = env::var_os("ORD_RUNNING_EXECUTABLE")
        .map(PathBuf::from)
        .unwrap_or(env::current_exe()?);
    if available_space(job)? < required
        || available_space(executable.parent().ok_or("Missing executable directory")?)?
            < 512 * 1024 * 1024
    {
        return Err(
            "Insufficient free space for staged binary, database dump, and recovery copies".into(),
        );
    }
    Ok(())
}

fn verify_signature(job: &Path) -> Result<()> {
    let keys: Vec<PathBuf> = match env::var_os("ORD_UPDATE_PUBLIC_KEY") {
        Some(path) => vec![PathBuf::from(path)],
        None => RELEASE_KEYS
            .iter()
            .enumerate()
            .map(|(index, pem)| {
                let path = job.join(format!("verify-{index}.pem"));
                durable_write(&path, pem.as_bytes())?;
                Ok(path)
            })
            .collect::<Result<_>>()?,
    };
    let verified = keys.iter().any(|key| {
        Command::new("openssl")
            .args(["dgst", "-sha256", "-verify"])
            .arg(key)
            .arg("-signature")
            .arg(job.join("manifest.sig"))
            .arg(job.join("manifest.json"))
            .output()
            .is_ok_and(|result| result.status.success())
    });
    if !verified {
        return Err("Release signature verification failed".into());
    }
    Ok(())
}

fn verify_and_stage(status: &mut Status, job: &Path) -> Result<()> {
    requirements()?;
    storage_requirements(job)?;
    let release = status.release.clone().ok_or("Missing release")?;
    release_files(&release)?;
    extension_support(&release)?;
    phase(
        status,
        "downloading",
        "Downloading signed manifest and platform binary.",
    )?;
    let name = format!("ord-{TARGET}");
    download(
        &release,
        &format!("{name}.json"),
        &job.join("manifest.json"),
        65536,
    )?;
    download(
        &release,
        &format!("{name}.sig"),
        &job.join("manifest.sig"),
        16384,
    )?;
    verify_signature(job)?;
    let manifest: Manifest = serde_json::from_slice(&fs::read(job.join("manifest.json"))?)?;
    validate_manifest(&manifest, &release)?;
    let mut os = Command::new(if cfg!(target_os = "macos") {
        "sw_vers"
    } else {
        "uname"
    });
    os.arg(if cfg!(target_os = "macos") {
        "-productVersion"
    } else {
        "-r"
    });
    let os_version = String::from_utf8(output(os)?)?;
    if os_version
        .trim()
        .split('.')
        .next()
        .and_then(|v| v.parse::<u32>().ok())
        .is_none_or(|v| v < manifest.min_os_major)
    {
        return Err("Operating system version is older than the release requires".into());
    }
    let (client, _) = database_tools()?;
    let (engine, version) = database_engine(client)?;
    let supported = match engine {
        Engine::Mysql => version.major >= u64::from(manifest.min_mysql_major),
        Engine::Mariadb => version >= Version::parse(&manifest.min_mariadb)?,
    };
    if !supported {
        return Err(
            "Release database version requirement is not met (MySQL 8+ or MariaDB 10.6+)".into(),
        );
    }
    download(&release, &name, &job.join("candidate"), 268435456)?;
    let mut file = File::open(job.join("candidate"))?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 65536];
    loop {
        let count = file.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        hasher.update(&buffer[..count]);
    }
    if format!("{:x}", hasher.finalize()) != manifest.binary_sha256.to_ascii_lowercase() {
        return Err("Release binary checksum mismatch".into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(job.join("candidate"), fs::Permissions::from_mode(0o700))?;
    }
    let mut command = Command::new(job.join("candidate"));
    command.arg("--ord-release-info");
    let info: serde_json::Value = serde_json::from_slice(&output(command)?)?;
    if info["version"] != release.version || info["target"] != TARGET || info["protocol"] != 1 {
        return Err("Verified binary does not implement the expected update protocol".into());
    }
    Ok(())
}

#[derive(Serialize, Deserialize)]
struct Recovery {
    database_identity: String,
    table_prefix: String,
    working_directory: PathBuf,
    previous_version: String,
    executable: PathBuf,
    database_dirty: bool,
    binary_replaced: bool,
}

fn install_binary(source: &Path, executable: &Path) -> Result<()> {
    let temporary =
        executable.with_file_name(format!(".ord-replacement-{:032x}", rand::random::<u128>()));
    let result = (|| -> Result<()> {
        let mut input = File::open(source)?;
        let mut destination = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&temporary)?;
        std::io::copy(&mut input, &mut destination)?;
        destination.set_permissions(fs::metadata(executable)?.permissions())?;
        destination.sync_all()?;
        fs::rename(&temporary, executable)?;
        File::open(executable.parent().ok_or("Missing executable parent")?)?.sync_all()?;
        Ok(())
    })();
    if temporary.exists() {
        let _ = fs::remove_file(temporary);
    }
    result
}

fn start(executable: &Path, job: &Path, token: &str) -> Result<Child> {
    let mut command = Command::new(executable);
    command
        .env("ORD_UPDATE_CHILD", token)
        .stdin(Stdio::null())
        .stdout(
            OpenOptions::new()
                .create(true)
                .append(true)
                .open(job.join("server.log"))?,
        )
        .stderr(
            OpenOptions::new()
                .create(true)
                .append(true)
                .open(job.join("server.log"))?,
        );
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    Ok(command.spawn()?)
}

fn probe_address() -> Result<std::net::SocketAddr> {
    let address = env::var("BIND_ADDRESS").unwrap_or_else(|_| {
        format!(
            "127.0.0.1:{}",
            env::var("PORT").unwrap_or_else(|_| "18765".into())
        )
    });
    let mut address: std::net::SocketAddr = address
        .parse()
        .map_err(|_| {
            "Set BIND_ADDRESS to a plain IP address and port (for example 127.0.0.1:8080) for updates"
        })?;
    if address.ip().is_unspecified() {
        address.set_ip(if address.is_ipv4() {
            "127.0.0.1".parse()?
        } else {
            "::1".parse()?
        });
    }
    if address.port() < 1024 {
        return Err("Updates need a fixed port of 1024 or higher. If you serve Ord on port 80 or 443, put a reverse proxy in front of it.".into());
    }
    Ok(address)
}

fn healthy(child: &mut Child, version: &str, token: &str) -> Result<()> {
    let address = probe_address()?;
    let seconds = env::var("ORD_UPDATE_HEALTH_SECONDS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(150);
    let deadline = Instant::now() + Duration::from_secs(seconds);
    let mut consecutive = 0;
    let mut exited = false;
    while Instant::now() < deadline {
        if !exited {
            exited = child.try_wait()?.is_some();
        }
        let mut command = Command::new("curl");
        command.args([
            "--disable",
            "--fail",
            "--silent",
            "--noproxy",
            "*",
            "--max-time",
            "2",
            "--max-filesize",
            "4096",
            "--header",
            &format!("x-ord-update-probe: {token}"),
            &format!("http://{address}/health"),
        ]);
        if let Ok(result) = command.output()
            && result.status.success()
            && String::from_utf8_lossy(&result.stdout) == format!("{version}:{token}")
        {
            consecutive += 1;
            if consecutive == 3 {
                return Ok(());
            }
        } else {
            consecutive = 0;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    if exited {
        return Err("Ord exited during startup and no restart answered; see server.log".into());
    }
    Err("Ord did not become healthy within the startup deadline".into())
}

fn clear_maintenance() -> Result<()> {
    if maintenance() || directory().join("probe").exists() {
        let _ = fs::remove_file(directory().join("probe"));
        fs::remove_file(directory().join("maintenance"))?;
        File::open(directory())?.sync_all()?;
    }
    Ok(())
}

fn restore_database(job: &Path, prefix: &str) -> Result<()> {
    let (client, _) = database_tools()?;
    let objects = ord_objects(client, prefix)?;
    let mut drop = String::from("SET FOREIGN_KEY_CHECKS=0;\n");
    for object in &objects {
        let kind = if object.view { "VIEW" } else { "TABLE" };
        drop += &format!(
            "DROP {kind} IF EXISTS `{}`;\n",
            object.name.replace('`', "``")
        );
    }
    drop += "SET FOREIGN_KEY_CHECKS=1;\n";
    durable_write(&job.join("restore.sql"), drop.as_bytes())?;
    for file in ["restore.sql", "database.sql"] {
        let mut command = database_command(client)?;
        command
            .stdin(File::open(job.join(file))?)
            .stdout(Stdio::null())
            .stderr(
                OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(job.join("restore.log"))?,
            );
        if !wait(&mut command.spawn()?, Duration::from_secs(1800))?.success() {
            return Err("Database recovery failed; maintenance retained. Restore database.sql manually before restarting".into());
        }
    }
    Ok(())
}

fn rollback(status: &mut Status, job: &Path, recovery: &Recovery, token: &str) -> Result<()> {
    phase(
        status,
        "rolling_back",
        "Restoring the previous binary and database; maintenance remains enabled.",
    )?;
    if recovery.database_dirty {
        restore_database(job, &recovery.table_prefix)?;
    }
    if recovery.binary_replaced {
        install_binary(&job.join("previous-binary"), &recovery.executable)?;
    }
    let mut old = start(&recovery.executable, job, token)?;
    if let Err(error) = healthy(&mut old, &recovery.previous_version, token) {
        stop(&mut old)?;
        return Err(error);
    }
    phase(
        status,
        "rolled_back",
        "Update failed. Previous binary and database restored successfully; inspect updater.log and server.log.",
    )?;
    clear_maintenance()
}

pub fn worker() -> Result<()> {
    let _update_lock = lock("update.lock")?;
    let mut status = status();
    if status.phase != "queued" {
        return Err("No queued update".into());
    }
    let job = status.job.clone().ok_or("Missing update directory")?;
    if let Err(error) = verify_and_stage(&mut status, &job) {
        phase(&mut status, "failed", &error.to_string())?;
        return Err(error);
    }
    let executable = fs::canonicalize(
        env::var_os("ORD_RUNNING_EXECUTABLE").ok_or("Missing running executable")?,
    )?;
    let mut recovery = Recovery {
        database_identity: database_identity()?,
        table_prefix: env::var("TABLE_PREFIX").unwrap_or_default(),
        working_directory: env::current_dir()?,
        previous_version: VERSION.into(),
        executable,
        database_dirty: false,
        binary_replaced: false,
    };
    atomic_json(&job.join("recovery.json"), &recovery)?;
    let token = format!(
        "{:032x}{:016x}",
        rand::random::<u128>(),
        rand::random::<u64>()
    );
    durable_write(&directory().join("probe"), token.as_bytes())?;
    durable_write(&directory().join("maintenance"), b"update")?;
    phase(
        &mut status,
        "stopping",
        "Maintenance enabled. Draining requests and stopping Ord.",
    )?;
    println!("STOP");
    std::io::stdout().flush()?;
    let deadline = Instant::now() + Duration::from_secs(120);
    let runtime = loop {
        match lock("runtime.lock") {
            Ok(file) => break file,
            Err(_) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(250)),
            Err(_) => {
                phase(
                    &mut status,
                    "recovery_required",
                    "Ord did not stop. Maintenance retained; inspect process state before recovery.",
                )?;
                return Err("Shutdown timeout".into());
            }
        }
    };
    let mut candidate: Option<Child> = None;
    let result = (|| -> Result<()> {
        compatibility(&Version::parse(
            &status.release.as_ref().ok_or("Missing release")?.version,
        )?)?;
        storage_requirements(&job)?;
        phase(
            &mut status,
            "backing_up",
            "Backing up the executable and the Ord database tables.",
        )?;
        fs::copy(&recovery.executable, job.join("previous-binary"))?;
        File::open(job.join("previous-binary"))?.sync_all()?;
        let (client, dump) = database_tools()?;
        let (engine, _) = database_engine(client)?;
        let objects = ord_objects(client, &recovery.table_prefix)?;
        if objects.is_empty() {
            let mut file = File::create(job.join("database.sql"))?;
            file.write_all(b"-- Ord update backup: no tables matched the table prefix\n")?;
            file.sync_all()?;
        } else {
            let mut command = database_command(dump)?;
            command.args([
                "--single-transaction",
                "--quick",
                "--triggers",
                "--hex-blob",
                "--no-tablespaces",
            ]);
            let tool_output = Command::new(dump).arg("--version").output()?;
            let tool = String::from_utf8_lossy(&tool_output.stdout);
            if !tool.to_ascii_lowercase().contains("mariadb") {
                command.arg("--column-statistics=0");
                if matches!(engine, Engine::Mysql) {
                    command.arg("--set-gtid-purged=OFF");
                }
            }
            command.args(
                objects
                    .iter()
                    .filter(|o| !o.view)
                    .chain(objects.iter().filter(|o| o.view))
                    .map(|o| o.name.as_str()),
            );
            command
                .stdout(File::create(job.join("database.sql"))?)
                .stderr(File::create(job.join("backup.log"))?);
            if !wait(&mut command.spawn()?, Duration::from_secs(1800))?.success()
                || fs::metadata(job.join("database.sql"))?.len() == 0
            {
                return Err("Database backup failed; original binary has not been replaced".into());
            }
            File::open(job.join("database.sql"))?.sync_all()?;
        }
        phase(
            &mut status,
            "installing",
            "Replacing executable; next startup applies Ord database migrations.",
        )?;
        recovery.binary_replaced = true;
        atomic_json(&job.join("recovery.json"), &recovery)?;
        install_binary(&job.join("candidate"), &recovery.executable)?;
        recovery.database_dirty = true;
        atomic_json(&job.join("recovery.json"), &recovery)?;
        Ok(())
    })();
    drop(runtime);
    let result = result.and_then(|_| {
        phase(
            &mut status,
            "verifying",
            "Starting updated Ord, applying migrations, and verifying database-backed health.",
        )?;
        candidate = Some(start(&recovery.executable, &job, &token)?);
        healthy(
            candidate.as_mut().ok_or("Missing child process")?,
            &status.release.as_ref().ok_or("Missing release")?.version,
            &token,
        )
    });
    match result {
        Ok(()) => {
            phase(
                &mut status,
                "complete",
                "Ord updated successfully. Binary and database backups have been retained.",
            )?;
            clear_maintenance()
        }
        Err(error) => {
            status.error = Some(error.to_string());
            eprintln!("Update failed: {error}");
            if let Some(mut child) = candidate
                && let Err(stop_error) = stop(&mut child)
            {
                phase(
                    &mut status,
                    "recovery_required",
                    "Could not stop the failed candidate. Maintenance retained; stop Ord before attempting database recovery.",
                )?;
                return Err(stop_error);
            }
            match rollback(&mut status, &job, &recovery, &token) {
                Ok(()) => Ok(()),
                Err(recovery_error) => {
                    phase(
                        &mut status,
                        "recovery_required",
                        &format!(
                            "Recovery failed: {recovery_error}. Backups retained; maintenance remains enabled."
                        ),
                    )?;
                    Err(recovery_error)
                }
            }
        }
    }
}

pub fn recover() -> Result<()> {
    if env::var("ORD_UPDATE_MODE").as_deref() == Ok("disabled") {
        return Err("Recovery requires the original installation".into());
    }
    let _update = lock("update.lock")?;
    let runtime = lock("runtime.lock")?;
    let mut status = status();
    if !maintenance() {
        return Err("Recovery is only permitted while update maintenance is enabled".into());
    }
    let job = status.job.clone().ok_or("Missing recovery directory")?;
    let recovery: Recovery = serde_json::from_slice(&fs::read(job.join("recovery.json"))?)?;
    if recovery.database_identity != database_identity()?
        || recovery.table_prefix != env::var("TABLE_PREFIX").unwrap_or_default()
        || recovery.working_directory != env::current_dir()?
    {
        return Err(
            "Recovery must use the original database target, table prefix, and working directory"
                .into(),
        );
    }
    let token = fs::read_to_string(directory().join("probe"))?;
    drop(runtime);
    if let Err(error) = rollback(&mut status, &job, &recovery, &token) {
        phase(
            &mut status,
            "recovery_required",
            &format!("Recovery failed: {error}. Maintenance retained."),
        )?;
        return Err(error);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    #[test]
    fn private_state_does_not_change_existing_directory_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let root = env::temp_dir().join(format!(
            "ord-state-permissions-{:032x}",
            rand::random::<u128>()
        ));
        fs::create_dir(&root).unwrap();
        fs::set_permissions(&root, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(private_directory(&root).is_err());
        assert_eq!(
            fs::metadata(&root).unwrap().permissions().mode() & 0o777,
            0o755
        );
        let state = root.join("private");
        private_directory(&state).unwrap();
        assert_eq!(
            fs::metadata(state).unwrap().permissions().mode() & 0o777,
            0o700
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn stable_upgrade_only() {
        assert!(!newer(VERSION));
        assert!(!newer("0.0.1"));
        assert!(!newer("9.0.0-beta.1"));
        assert!(!newer("invalid"));
        assert!(newer(&format!(
            "{}.0.0",
            Version::parse(VERSION).unwrap().major + 1
        )));
    }
    #[test]
    fn release_source_range_is_valid_when_configured() {
        if let Ok(range) = env::var("ORD_RELEASE_FROM") {
            VersionReq::parse(&range).expect("Invalid ORD_RELEASE_FROM");
        }
    }

    #[test]
    fn manifest_binds_version_platform_and_source() {
        let next = format!("{}.0.0", Version::parse(VERSION).unwrap().major + 1);
        let release = Release {
            version: next.clone(),
            notes: String::new(),
            published_at: String::new(),
            tag: format!("v{next}"),
            assets: vec![],
        };
        let mut manifest = Manifest {
            protocol: 1,
            version: next.clone(),
            target: TARGET.into(),
            from: format!("={VERSION}"),
            binary_sha256: "a".repeat(64),
            min_mysql_major: 8,
            min_mariadb: "10.6.0".into(),
            min_os_major: 5,
        };
        assert!(validate_manifest(&manifest, &release).is_ok());
        manifest.target = "wrong-platform".into();
        assert!(validate_manifest(&manifest, &release).is_err());
        manifest.target = TARGET.into();
        manifest.from = format!(">{VERSION}");
        assert!(validate_manifest(&manifest, &release).is_err());
        manifest.from = "*".into();
        manifest.version = format!("{next}-mismatch");
        assert!(validate_manifest(&manifest, &release).is_err());
    }
    #[test]
    fn only_terminal_states_allow_another_update() {
        for name in [
            "queued",
            "downloading",
            "stopping",
            "backing_up",
            "installing",
            "verifying",
            "rolling_back",
            "recovery_required",
        ] {
            assert!(active(&Status {
                phase: name.into(),
                ..Status::default()
            }));
        }
        for name in ["idle", "checked", "complete", "rolled_back", "failed"] {
            assert!(!active(&Status {
                phase: name.into(),
                ..Status::default()
            }));
        }
    }
}
