//! Register a user's spoke network service with an explicitly selected supervisor.

use sha2::{Digest, Sha256};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

#[cfg(any(windows, test))]
mod windows;

/// Supported per-user supervisors. Windows registration requires explicit staging.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Platform {
    Systemd,
    Launchd,
    Windows,
}

/// Explicit paths and user identity for one spoke service.
#[derive(Clone, Debug)]
pub(crate) struct Options {
    /// Supervisor type.
    pub platform: Platform,
    /// Absolute mairc data directory.
    pub home: PathBuf,
    /// Absolute directory for user service definitions.
    pub service_dir: PathBuf,
    /// Absolute path of mairc-net.
    pub binary: PathBuf,
    /// Absolute path to the selected service manager.
    pub manager: PathBuf,
    /// User ID for the launchd GUI domain.
    pub uid: u32,
}

/// Local service status, which does not establish Tor or hub reachability.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ServiceStatus {
    Running,
    Unavailable,
}

/// Resolve a per-user service name and the platform's absolute manager path.
///
/// A custom mairc home is passed to the service explicitly. No manager is invoked here.
pub(crate) fn options(home: &Path, binary: PathBuf) -> Result<Options, &'static str> {
    #[cfg(windows)]
    {
        let options = Options {
            platform: Platform::Windows,
            home: home.to_owned(),
            binary,
            // The task definition is sent directly to the manager, never written here.
            service_dir: home.to_owned(),
            manager: windows::manager_path()?,
            uid: 0,
        };
        validate(&options)?;
        Ok(options)
    }
    #[cfg(not(windows))]
    {
        let user = std::env::home_dir().ok_or("spoke service directory unavailable")?;
        let (platform, service_dir, manager) = if cfg!(target_os = "linux") {
            let dir = std::env::var_os("XDG_CONFIG_HOME")
                .map(PathBuf::from)
                .filter(|path| path.is_absolute())
                .unwrap_or_else(|| user.join(".config"));
            (
                Platform::Systemd,
                dir.join("systemd/user"),
                "/usr/bin/systemctl",
            )
        } else if cfg!(target_os = "macos") {
            (
                Platform::Launchd,
                user.join("Library/LaunchAgents"),
                "/bin/launchctl",
            )
        } else {
            return Err("spoke service unavailable on this platform");
        };
        #[cfg(unix)]
        let uid = unsafe { libc::geteuid() };
        #[cfg(not(unix))]
        let uid = 0;
        let options = Options {
            platform,
            home: home.to_owned(),
            binary,
            service_dir,
            manager: PathBuf::from(manager),
            uid,
        };
        validate(&options)?;
        Ok(options)
    }
}

fn key(home: &Path) -> String {
    hex::encode(&Sha256::digest(home.to_string_lossy().as_bytes())[..8])
}
fn label(o: &Options) -> String {
    format!("local.mairc.spoke.{}", key(&o.home))
}
fn filename(o: &Options) -> String {
    match o.platform {
        Platform::Systemd => format!("mairc-spoke-{}.service", key(&o.home)),
        Platform::Launchd => format!("{}.plist", label(o)),
        Platform::Windows => String::new(),
    }
}

fn validate(o: &Options) -> Result<(), &'static str> {
    for p in [&o.home, &o.service_dir, &o.binary, &o.manager] {
        if !p.is_absolute() || p.to_str().is_none_or(|s| s.chars().any(char::is_control)) {
            return Err("invalid spoke service path");
        }
    }
    // systemd rejects these bytes in the executable even after unquoting.
    // The home is a separate argument and can use the normal unit escapes.
    if o.platform == Platform::Systemd && o.binary.to_string_lossy().contains(['"', '\'', '\\']) {
        return Err("invalid spoke service path");
    }
    if !cfg!(windows) && o.platform == Platform::Windows {
        return Err("spoke service unavailable on this platform");
    }
    Ok(())
}

fn systemd_quote(p: &Path) -> String {
    format!(
        "\"{}\"",
        p.to_string_lossy()
            .replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('%', "%%")
    )
}
fn xml(p: &Path) -> String {
    p.to_string_lossy()
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}
/// Render the exact supervisor file for review without writing or running it.
pub(crate) fn definition(o: &Options) -> Result<String, &'static str> {
    validate(o)?;
    match o.platform {
        Platform::Systemd => Ok(format!(
            "# Managed by mairc spoke service.\n[Unit]\nDescription=mairc spoke network service\nStartLimitIntervalSec=60\nStartLimitBurst=5\n\n[Service]\nExecStart={} spoke {}\nRestart=on-failure\nRestartSec=5s\n\n[Install]\nWantedBy=default.target\n",
            systemd_quote(&o.binary),
            // systemd expands environment variables in arguments. The path
            // it uses to locate the executable keeps each dollar literally.
            systemd_quote(&o.home).replace('$', "$$")
        )),
        Platform::Launchd => Ok(format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!-- Managed by mairc spoke service. -->\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\"><dict><key>Label</key><string>{}</string><key>ProgramArguments</key><array><string>{}</string><string>spoke</string><string>{}</string></array><key>RunAtLoad</key><true/><key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict><key>ThrottleInterval</key><integer>5</integer></dict></plist>\n",
            label(o),
            xml(&o.binary),
            xml(&o.home)
        )),
        #[cfg(windows)]
        Platform::Windows => windows::render(&o.binary, &o.home),
        #[cfg(not(windows))]
        Platform::Windows => Err("spoke service unavailable on this platform"),
    }
}

/// Persist the spoke role before service registration or network startup.
///
/// Existing private regular markers are retained. Unix ownership and modes are checked.
#[cfg(unix)]
pub(crate) fn ensure_spoke_role(home: &Path) -> Result<(), &'static str> {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    if !home.is_absolute() {
        return Err("invalid spoke service path");
    }
    crate::create_dirs(home, 0o700).map_err(|_| "spoke home unavailable")?;
    let meta = fs::symlink_metadata(home).map_err(|_| "spoke home unavailable")?;
    if !meta.is_dir() || meta.uid() != unsafe { libc::geteuid() } || meta.mode() & 0o077 != 0 {
        return Err("insecure spoke home");
    }
    let path = home.join("spoke");
    match fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)
    {
        Ok(file) => {
            file.sync_all().map_err(|_| "spoke role unavailable")?;
            fs::File::open(home)
                .and_then(|f| f.sync_all())
                .map_err(|_| "spoke role unavailable")?;
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            let meta = fs::symlink_metadata(path).map_err(|_| "spoke role unavailable")?;
            if !meta.is_file()
                || meta.uid() != unsafe { libc::geteuid() }
                || meta.mode() & 0o077 != 0
                || meta.nlink() != 1
            {
                return Err("insecure spoke role");
            }
        }
        Err(_) => return Err("spoke role unavailable"),
    }
    Ok(())
}

/// Create a protected Windows home and persist the spoke role before enrollment.
#[cfg(windows)]
pub(crate) fn ensure_spoke_role(home: &Path) -> Result<(), &'static str> {
    crate::windows_store::ensure_directory(home).map_err(|_| "insecure spoke home")?;
    crate::windows_store::create_or_read(home, "spoke", b"", 0)
        .map(|_| ())
        .map_err(|_| "insecure spoke role")
}

/// Fail closed on platforms without a private store.
#[cfg(not(any(unix, windows)))]
pub(crate) fn ensure_spoke_role(_home: &Path) -> Result<(), &'static str> {
    Err("spoke service unavailable on this platform")
}

fn invoke(o: &Options, args: &[&str]) -> Result<bool, &'static str> {
    Command::new(&o.manager)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .map_err(|_| "spoke service manager unavailable")
}

const LOADED_CONFLICT: &str = "spoke service definition conflicts with a loaded unit";
const MANAGER_UNAVAILABLE: &str = "spoke service manager unavailable";

fn systemd_loaded(o: &Options, name: &str, path: &Path) -> Result<bool, &'static str> {
    let result = Command::new(&o.manager)
        .args([
            "--user",
            "show",
            "--all",
            "--property=LoadState,FragmentPath,DropInPaths",
            "--",
            name,
        ])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .map_err(|_| MANAGER_UNAVAILABLE)?;
    if !result.status.success() {
        return Err(MANAGER_UNAVAILABLE);
    }
    let text = std::str::from_utf8(&result.stdout).map_err(|_| MANAGER_UNAVAILABLE)?;
    let (mut state, mut fragment, mut drop_ins) = (None, None, None);
    for line in text.lines().filter(|line| !line.is_empty()) {
        let (key, value) = line.split_once('=').ok_or(MANAGER_UNAVAILABLE)?;
        let entry = match key {
            "LoadState" => &mut state,
            "FragmentPath" => &mut fragment,
            "DropInPaths" => &mut drop_ins,
            _ => return Err(MANAGER_UNAVAILABLE),
        };
        if entry.replace(value).is_some() {
            return Err(MANAGER_UNAVAILABLE);
        }
    }
    match (state, fragment, drop_ins) {
        (Some("not-found"), Some(""), Some("")) => Ok(false),
        (Some("loaded"), Some(fragment), Some("")) if Path::new(fragment) == path => Ok(true),
        (Some(_), Some(_), Some(_)) => Err(LOADED_CONFLICT),
        _ => Err(MANAGER_UNAVAILABLE),
    }
}

fn unchanged_file(path: &Path, body: &str) -> Result<bool, &'static str> {
    const CONFLICT: &str = "spoke service definition conflicts with an existing file";
    const UNAVAILABLE: &str = "spoke service definition unavailable";
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() => {
            if fs::read(path).map_err(|_| UNAVAILABLE)? == body.as_bytes() {
                Ok(true)
            } else {
                Err(CONFLICT)
            }
        }
        Ok(_) => Err(CONFLICT),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(_) => Err(UNAVAILABLE),
    }
}

fn managed_file(o: &Options, body: &str) -> Result<PathBuf, &'static str> {
    let meta =
        fs::symlink_metadata(&o.service_dir).map_err(|_| "spoke service directory unavailable")?;
    if !meta.is_dir() || meta.file_type().is_symlink() {
        return Err("spoke service directory unavailable");
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.uid() != unsafe { libc::geteuid() } || meta.mode() & 0o022 != 0 {
            return Err("insecure spoke service directory");
        }
    }
    let path = o.service_dir.join(filename(o));
    if unchanged_file(&path, body)? {
        return Ok(path);
    }
    let temp = o.service_dir.join(format!(
        ".mairc-spoke-{}-{}",
        key(&o.home),
        std::process::id()
    ));
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts
        .open(&temp)
        .map_err(|_| "spoke service definition unavailable")?;
    let result = (|| {
        file.write_all(body.as_bytes())
            .map_err(|_| "spoke service definition unavailable")?;
        file.sync_all()
            .map_err(|_| "spoke service definition unavailable")?;
        fs::hard_link(&temp, &path)
            .map_err(|_| "spoke service definition conflicts with an existing file")?;
        fs::remove_file(&temp).map_err(|_| "spoke service definition unavailable")?;
        fs::File::open(&o.service_dir)
            .and_then(|f| f.sync_all())
            .map_err(|_| "spoke service definition unavailable")?;
        Ok(path)
    })();
    let _ = fs::remove_file(temp);
    result
}

/// Register and start a service, preserving the role on failure.
///
/// Existing different definitions are not overwritten. Manager failures are retryable.
pub(crate) fn install(o: &Options) -> Result<(), &'static str> {
    validate(o)?;
    ensure_spoke_role(&o.home)?;
    #[cfg(windows)]
    if o.platform == Platform::Windows {
        return windows::stage_install(&o.binary, &o.home);
    }
    let body = definition(o)?;
    let name = filename(o);
    let path = o.service_dir.join(&name);
    if o.platform == Platform::Systemd
        && systemd_loaded(o, &name, &path)?
        && !unchanged_file(&path, &body)?
    {
        return Err(LOADED_CONFLICT);
    }
    let path = managed_file(o, &body)?;
    match o.platform {
        Platform::Systemd => {
            if !invoke(o, &["--user", "daemon-reload"])? {
                return Err("spoke service registration failed");
            }
            if !systemd_loaded(o, &name, &path)? {
                return Err("spoke service registration failed");
            }
            if !invoke(o, &["--user", "enable", "--now", &name])? {
                return Err("spoke service registration failed");
            }
        }
        Platform::Launchd => {
            let domain = format!("gui/{}", o.uid);
            let target = format!("{domain}/{}", label(o));
            if !invoke(o, &["print", &target])? {
                if !invoke(
                    o,
                    &[
                        "bootstrap",
                        &domain,
                        path.to_str().ok_or("invalid spoke service path")?,
                    ],
                )? {
                    return Err("spoke service registration failed");
                }
            } else if !invoke(o, &["kickstart", &target])? {
                return Err("spoke service registration failed");
            }
        }
        Platform::Windows => return Err("spoke service unavailable on this platform"),
    }
    Ok(())
}

/// Query only the local service manager, independently of Tor and hub health.
pub(crate) fn status(o: &Options) -> Result<ServiceStatus, &'static str> {
    validate(o)?;
    let active = match o.platform {
        #[cfg(windows)]
        Platform::Windows => windows::stage_status(&o.binary, &o.home)?,
        Platform::Systemd => {
            let name = filename(o);
            let path = o.service_dir.join(&name);
            unchanged_file(&path, &definition(o)?)?
                && systemd_loaded(o, &name, &path)?
                && invoke(o, &["--user", "is-active", "--quiet", &name])?
        }
        Platform::Launchd => {
            let target = format!("gui/{}/{}", o.uid, label(o));
            let output = Command::new(&o.manager)
                .args(["print", &target])
                .stdin(Stdio::null())
                .stderr(Stdio::null())
                .output()
                .map_err(|_| "spoke service manager unavailable")?;
            output.status.success()
                && String::from_utf8_lossy(&output.stdout)
                    .lines()
                    .any(|line| line.trim() == "state = running")
        }
        #[cfg(not(windows))]
        Platform::Windows => return Err("spoke service unavailable on this platform"),
    };
    Ok(if active {
        ServiceStatus::Running
    } else {
        ServiceStatus::Unavailable
    })
}

/// Remove only an unchanged definition belonging to this spoke.
///
/// The spoke role remains set even after removal or an error.
pub(crate) fn remove(o: &Options) -> Result<(), &'static str> {
    validate(o)?;
    #[cfg(windows)]
    if o.platform == Platform::Windows {
        return windows::stage_remove(&o.binary, &o.home);
    }
    let path = o.service_dir.join(filename(o));
    if !unchanged_file(&path, &definition(o)?)? {
        return Ok(());
    }
    let name = filename(o);
    let ok = match o.platform {
        Platform::Systemd => {
            !systemd_loaded(o, &name, &path)? || invoke(o, &["--user", "disable", "--now", &name])?
        }
        Platform::Launchd => {
            let target = format!("gui/{}/{}", o.uid, label(o));
            !invoke(o, &["print", &target])? || invoke(o, &["bootout", &target])?
        }
        Platform::Windows => false,
    };
    if !ok {
        return Err("spoke service removal failed");
    }
    fs::remove_file(path).map_err(|_| "spoke service removal failed")?;
    if o.platform == Platform::Systemd && !invoke(o, &["--user", "daemon-reload"])? {
        return Err("spoke service removal failed");
    }
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn fixture(root: &Path, platform: Platform) -> Options {
        let home = root.join("spoke home %$");
        let service_dir = root.join("services");
        fs::create_dir(&service_dir).unwrap();
        fs::set_permissions(&service_dir, fs::Permissions::from_mode(0o700)).unwrap();
        let manager = root.join("mock-manager");
        let script = if platform == Platform::Systemd {
            r#"#!/bin/sh
base=${0%/*}
printf '%s\n' "$*" >> "$base/manager-calls"
if [ "$2" = show ]; then
    for name; do :; done
    unit="$base/services/$name"
    if [ -f "$base/manager-state" ]; then
        /bin/cat "$base/manager-state"
    elif [ -f "$unit" ]; then
        printf 'FragmentPath=%s\nDropInPaths=\nLoadState=loaded\n' "$unit"
    else
        printf 'LoadState=not-found\nFragmentPath=\nDropInPaths=\n'
    fi
fi
"#
        } else {
            "#!/bin/sh\nexit 0\n"
        };
        fs::write(&manager, script).unwrap();
        fs::set_permissions(&manager, fs::Permissions::from_mode(0o700)).unwrap();
        Options {
            platform,
            home,
            service_dir,
            binary: root.join("a b%$&.bin"),
            manager,
            uid: 123,
        }
    }

    #[test]
    fn systemd_rejects_unsupported_executables_but_escapes_home_arguments() {
        let tmp = tempfile::tempdir().unwrap();
        let mut o = fixture(tmp.path(), Platform::Systemd);
        o.home = PathBuf::from("/home/it'\"s\\here%$");
        o.binary = PathBuf::from("/a %$ &/mairc-net");
        let body = definition(&o).unwrap();
        assert!(
            body.contains(
                "ExecStart=\"/a %%$ &/mairc-net\" spoke \"/home/it'\\\"s\\\\here%%$$\"\n"
            )
        );
        o.home = tmp.path().join("spoke");
        for unsupported in ['"', '\'', '\\'] {
            o.binary = tmp
                .path()
                .join(format!("a{unsupported}b"))
                .join("mairc-net");
            assert_eq!(definition(&o), Err("invalid spoke service path"));
            assert_eq!(install(&o), Err("invalid spoke service path"));
            assert!(!o.service_dir.join(filename(&o)).exists());
        }
    }

    #[test]
    fn systemd_registers_idempotently_and_preserves_edited_files() {
        let tmp = tempfile::tempdir().unwrap();
        let o = fixture(tmp.path(), Platform::Systemd);
        install(&o).unwrap();
        install(&o).unwrap();
        assert!(o.home.join("spoke").is_file());
        assert_eq!(status(&o).unwrap(), ServiceStatus::Running);
        let unit = o.service_dir.join(filename(&o));
        let body = fs::read_to_string(&unit).unwrap();
        assert!(body.contains("ExecStart=\""));
        assert!(body.contains("%%$$"));
        assert!(body.contains("Restart=on-failure\nRestartSec=5s"));
        fs::write(&unit, "user edit").unwrap();
        assert!(remove(&o).is_err());
        assert_eq!(fs::read_to_string(unit).unwrap(), "user edit");
        assert!(o.home.join("spoke").is_file());
    }

    #[test]
    fn systemd_refuses_unmanaged_loaded_units_and_overrides() {
        let tmp = tempfile::tempdir().unwrap();
        let o = fixture(tmp.path(), Platform::Systemd);
        let state = tmp.path().join("manager-state");
        let calls = tmp.path().join("manager-calls");
        let unit = o.service_dir.join(filename(&o));
        for fragment in [
            Path::new("/foreign/spoke.service"),
            Path::new(""),
            unit.as_path(),
        ] {
            fs::write(
                &state,
                format!(
                    "LoadState=loaded\nFragmentPath={}\nDropInPaths=\n",
                    fragment.display()
                ),
            )
            .unwrap();
            assert_eq!(install(&o), Err(LOADED_CONFLICT));
            assert!(!unit.exists());
        }
        assert!(
            !fs::read_to_string(&calls)
                .unwrap()
                .contains("daemon-reload")
        );
        fs::remove_file(&state).unwrap();
        install(&o).unwrap();
        fs::write(&calls, "").unwrap();
        fs::write(
            &state,
            format!(
                "LoadState=loaded\nFragmentPath={}\nDropInPaths=/override.conf\n",
                unit.display()
            ),
        )
        .unwrap();
        assert_eq!(install(&o), Err(LOADED_CONFLICT));
        assert_eq!(status(&o), Err(LOADED_CONFLICT));
        assert_eq!(remove(&o), Err(LOADED_CONFLICT));
        assert_eq!(fs::read_to_string(unit).unwrap(), definition(&o).unwrap());
        let calls = fs::read_to_string(calls).unwrap();
        assert!(!calls.contains("enable"));
        assert!(!calls.contains("disable"));
        assert!(!calls.contains("daemon-reload"));
    }

    #[test]
    fn failure_retains_role_and_can_retry_then_remove() {
        let tmp = tempfile::tempdir().unwrap();
        let mut o = fixture(tmp.path(), Platform::Systemd);
        let manager = o.manager.clone();
        o.manager = tmp.path().join("missing-manager");
        assert_eq!(install(&o), Err("spoke service manager unavailable"));
        assert!(o.home.join("spoke").is_file());
        o.manager = manager;
        install(&o).unwrap();
        remove(&o).unwrap();
        remove(&o).unwrap();
        assert!(o.home.join("spoke").is_file());
    }

    #[test]
    fn launchd_escapes_arguments_and_windows_fails_closed() {
        let tmp = tempfile::tempdir().unwrap();
        let mut o = fixture(tmp.path(), Platform::Launchd);
        o.binary = tmp.path().join("a b%$&\".bin");
        install(&o).unwrap();
        let body = fs::read_to_string(o.service_dir.join(filename(&o))).unwrap();
        assert!(body.contains("&amp;&quot;"));
        assert!(body.contains("<key>ThrottleInterval</key><integer>5</integer>"));
        assert_eq!(status(&o).unwrap(), ServiceStatus::Unavailable);
        o.platform = Platform::Windows;
        assert_eq!(
            install(&o),
            Err("spoke service unavailable on this platform")
        );
    }
}
