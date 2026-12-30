//! Staged Windows Task Scheduler definition and conflict checks.
//!
//! The CLI gates registration explicitly. Each manager action verifies task
//! and folder security and the complete registered definition before use.

use sha2::{Digest, Sha256};
use std::path::Path;

const INVALID: &str = "invalid spoke service path";
const CONFLICT: &str = "spoke service definition conflicts with an existing task";
#[cfg(windows)]
const UNAVAILABLE: &str = "spoke service unavailable on this platform";

type Result<T> = std::result::Result<T, &'static str>;

/// An exact, validated task specification for the current interactive user.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct Spec {
    /// SID supplied from the current process token, never from a caller string.
    pub sid: String,
    /// Deterministic task name within the private per-user folder.
    pub name: String,
    /// Absolute executable path.
    pub binary: String,
    /// Absolute spoke home path.
    pub home: String,
    /// Complete requested task XML, including the executable and its arguments.
    pub xml: String,
}

fn sid_valid(s: &str) -> bool {
    let Some(tail) = s.strip_prefix("S-1-") else {
        return false;
    };
    let fields: Vec<_> = tail.split('-').collect();
    fields.len() >= 2
        && fields.len() <= 16
        && fields.iter().all(|f| {
            !f.is_empty()
                && (f.len() == 1 || !f.starts_with('0'))
                && f.bytes().all(|c| c.is_ascii_digit())
                && f.parse::<u64>().is_ok()
        })
}

// Reject device and UNC paths, relative components, control characters and
// environment expansions. A native adapter must separately verify file ACLs.
fn path_text(path: &Path) -> Result<&str> {
    let s = path.to_str().ok_or(INVALID)?;
    let b = s.as_bytes();
    if b.len() < 4
        || !b[0].is_ascii_alphabetic()
        || b[1] != b':'
        || b[2] != b'\\'
        || s.chars()
            .any(|c| c.is_control() || matches!(c, '%' | '"' | '/' | '<' | '>' | '|' | '?' | '*'))
        || s[3..].split('\\').any(|c| {
            c.is_empty()
                || c == "."
                || c == ".."
                || c.contains(':')
                || c.ends_with('.')
                || c.ends_with(' ')
        })
    {
        return Err(INVALID);
    }
    Ok(s)
}

fn xml(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

/// Render the requested definition; this does not consult or modify Windows.
///
/// `sid` must be obtained from the current user token and the caller must reject
/// elevated/system accounts. Paths require separate trusted-object validation.
pub(super) fn definition(sid: &str, binary: &Path, home: &Path) -> Result<Spec> {
    if !sid_valid(sid) {
        return Err(INVALID);
    }
    let binary = path_text(binary)?;
    let home = path_text(home)?;
    if !binary.to_ascii_lowercase().ends_with(".exe") {
        return Err(INVALID);
    }
    let digest = Sha256::digest(format!("{sid}\0{home}").as_bytes());
    let name = format!("mairc-spoke-{}", hex::encode(&digest[..16]));
    // Interior quotes and trailing separators have already been rejected, so
    // this is one Windows argv argument even when the path contains spaces.
    let args = format!("spoke \"{home}\"");
    let xml = format!(
        concat!(
            "<?xml version=\"1.0\" encoding=\"UTF-16\"?>",
            "<Task version=\"1.4\" xmlns=\"http://schemas.microsoft.com/windows/2004/02/mit/task\">",
            "<Triggers><LogonTrigger><Enabled>true</Enabled><UserId>{0}</UserId></LogonTrigger></Triggers>",
            "<Principals><Principal id=\"User\"><UserId>{0}</UserId><LogonType>InteractiveToken</LogonType><RunLevel>LeastPrivilege</RunLevel></Principal></Principals>",
            "<Settings><MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy><DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>",
            "<StopIfGoingOnBatteries>false</StopIfGoingOnBatteries><AllowStartOnDemand>true</AllowStartOnDemand>",
            "<Enabled>true</Enabled><ExecutionTimeLimit>PT0S</ExecutionTimeLimit>",
            "<RestartOnFailure><Interval>PT1M</Interval><Count>5</Count></RestartOnFailure></Settings>",
            "<Actions Context=\"User\"><Exec><Command>{1}</Command><Arguments>{2}</Arguments></Exec></Actions></Task>"
        ),
        xml(sid),
        xml(binary),
        xml(&args)
    );
    Ok(Spec {
        sid: sid.to_owned(),
        name,
        binary: binary.to_owned(),
        home: home.to_owned(),
        xml,
    })
}

/// Manager-observed task with security and complete normalized definition.
///
/// The native adapter must compute `definition_matches` from every effective
/// property, including defaults, triggers, actions, principals and settings;
/// a description, name or saved hash alone is not ownership proof.
#[derive(Clone, Copy, Debug)]
pub(super) struct Observation {
    pub folder_private: bool,
    pub task_private: bool,
    pub owner_current_user: bool,
    pub definition_matches: bool,
    pub running: bool,
}

fn check(observed: Observation) -> Result<Observation> {
    if observed.folder_private
        && observed.task_private
        && observed.owner_current_user
        && observed.definition_matches
    {
        Ok(observed)
    } else {
        Err(CONFLICT)
    }
}

// This boundary must be implemented with a private user-and-SYSTEM task
// folder, current-token SID, and complete scheduler property inspection. The
// methods are deliberately limited to one deterministic name.
trait Manager {
    fn observe(&mut self, spec: &Spec) -> Result<Option<Observation>>;
    fn create_new(&mut self, spec: &Spec) -> Result<()>;
    fn start(&mut self, spec: &Spec) -> Result<()>;
    fn stop(&mut self, spec: &Spec) -> Result<()>;
    fn delete(&mut self, spec: &Spec) -> Result<()>;
}

fn install<M: Manager>(manager: &mut M, spec: &Spec) -> Result<()> {
    match manager.observe(spec)? {
        Some(task) => {
            check(task)?;
        }
        None => {
            manager.create_new(spec)?;
        }
    }
    // Creation can race another registration and is never an update. Re-read
    // before starting; a failed or interrupted create is safely retryable.
    check(manager.observe(spec)?.ok_or(CONFLICT)?)?;
    manager.start(spec)
}

fn status<M: Manager>(manager: &mut M, spec: &Spec) -> Result<bool> {
    match manager.observe(spec)? {
        Some(task) => Ok(check(task)?.running),
        None => Ok(false),
    }
}

fn remove<M: Manager>(manager: &mut M, spec: &Spec) -> Result<()> {
    match manager.observe(spec)? {
        None => return Ok(()),
        Some(task) => {
            check(task)?;
        }
    }
    manager.stop(spec)?;
    check(manager.observe(spec)?.ok_or(CONFLICT)?)?;
    manager.delete(spec)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fake {
        task: Option<Observation>,
        events: Vec<&'static str>,
    }

    impl Manager for Fake {
        fn observe(&mut self, _: &Spec) -> Result<Option<Observation>> {
            self.events.push("observe");
            Ok(self.task)
        }
        fn create_new(&mut self, _: &Spec) -> Result<()> {
            self.events.push("create");
            if self.task.is_some() {
                return Err(CONFLICT);
            }
            self.task = Some(Observation {
                folder_private: true,
                task_private: true,
                owner_current_user: true,
                definition_matches: true,
                running: false,
            });
            Ok(())
        }
        fn start(&mut self, _: &Spec) -> Result<()> {
            self.events.push("start");
            Ok(())
        }
        fn stop(&mut self, _: &Spec) -> Result<()> {
            self.events.push("stop");
            Ok(())
        }
        fn delete(&mut self, _: &Spec) -> Result<()> {
            self.events.push("delete");
            self.task = None;
            Ok(())
        }
    }

    #[test]
    fn lifecycle_checks_before_each_mutation() {
        let spec = definition(
            "S-1-5-21-1-2-3-1001",
            Path::new(r"C:\a.exe"),
            Path::new(r"C:\home"),
        )
        .unwrap();
        let mut m = Fake {
            task: None,
            events: Vec::new(),
        };
        install(&mut m, &spec).unwrap();
        assert_eq!(m.events, ["observe", "create", "observe", "start"]);
        m.events.clear();
        install(&mut m, &spec).unwrap();
        assert_eq!(m.events, ["observe", "observe", "start"]);
        m.task.as_mut().unwrap().definition_matches = false;
        m.events.clear();
        assert_eq!(remove(&mut m, &spec), Err(CONFLICT));
        assert_eq!(m.events, ["observe"]);
        m.task.as_mut().unwrap().definition_matches = true;
        m.events.clear();
        remove(&mut m, &spec).unwrap();
        assert_eq!(m.events, ["observe", "stop", "observe", "delete"]);
        assert!(!status(&mut m, &spec).unwrap());
    }

    #[test]
    fn replacement_after_stop_prevents_deletion() {
        struct Replaced {
            observed: usize,
            deleted: bool,
        }
        impl Manager for Replaced {
            fn observe(&mut self, _: &Spec) -> Result<Option<Observation>> {
                self.observed += 1;
                Ok(Some(Observation {
                    folder_private: true,
                    task_private: true,
                    owner_current_user: true,
                    definition_matches: self.observed == 1,
                    running: false,
                }))
            }
            fn create_new(&mut self, _: &Spec) -> Result<()> {
                panic!("unexpected create")
            }
            fn start(&mut self, _: &Spec) -> Result<()> {
                panic!("unexpected start")
            }
            fn stop(&mut self, _: &Spec) -> Result<()> {
                Ok(())
            }
            fn delete(&mut self, _: &Spec) -> Result<()> {
                self.deleted = true;
                Ok(())
            }
        }
        let spec = definition(
            "S-1-5-21-1-2-3-1001",
            Path::new(r"C:\a.exe"),
            Path::new(r"C:\home"),
        )
        .unwrap();
        let mut manager = Replaced {
            observed: 0,
            deleted: false,
        };
        assert_eq!(remove(&mut manager, &spec), Err(CONFLICT));
        assert!(!manager.deleted);
    }

    #[test]
    fn definition_binds_sid_paths_and_restart_policy() {
        let spec = definition(
            "S-1-5-21-1-2-3-1001",
            Path::new(r"C:\Apps\mairc-net.exe"),
            Path::new(r"C:\Users\A & B\mairc"),
        )
        .unwrap();
        assert!(spec.xml.contains(
            "<LogonType>InteractiveToken</LogonType><RunLevel>LeastPrivilege</RunLevel>"
        ));
        assert!(
            spec.xml
                .contains("<Interval>PT1M</Interval><Count>5</Count>")
        );
        assert!(
            spec.xml
                .contains("<Arguments>spoke &quot;C:\\Users\\A &amp; B\\mairc&quot;</Arguments>")
        );
        assert!(spec.name.starts_with("mairc-spoke-"));
        assert_ne!(
            spec.name,
            definition(
                "S-1-5-21-1-2-3-1002",
                Path::new(r"C:\Apps\mairc-net.exe"),
                Path::new(r"C:\Users\A & B\mairc")
            )
            .unwrap()
            .name
        );
    }

    #[test]
    fn rejects_unsafe_paths_and_sid() {
        for path in [
            r"C:\a\..\b",
            r"C:\a\%TEMP%",
            r"\\server\share\app.exe",
            r"C:\a\b\",
            "C:\\a\\evil\".exe",
            r"C:\a\x:stream",
        ] {
            assert!(
                definition(
                    "S-1-5-21-1-2-3-1001",
                    Path::new(path),
                    Path::new(r"C:\home")
                )
                .is_err()
            );
        }
        assert!(definition("S-1-5-21-01", Path::new(r"C:\a.exe"), Path::new(r"C:\home")).is_err());
    }

    #[test]
    fn rejects_changed_or_untrusted_entries() {
        let good = Observation {
            folder_private: true,
            task_private: true,
            owner_current_user: true,
            definition_matches: true,
            running: false,
        };
        assert!(check(good).is_ok());
        for bad in [
            Observation {
                folder_private: false,
                ..good
            },
            Observation {
                task_private: false,
                ..good
            },
            Observation {
                owner_current_user: false,
                ..good
            },
            Observation {
                definition_matches: false,
                ..good
            },
        ] {
            assert_eq!(check(bad).unwrap_err(), CONFLICT);
        }
    }
}

// Static code only: all task names, paths, SIDs and XML arrive as JSON on
// private stdin. This adapter is staging-only until reviewed on Windows.
#[cfg(windows)]
const SCRIPT: &str = r#"
$ErrorActionPreference = 'Stop'
[Console]::InputEncoding = [System.Text.UTF8Encoding]::new($false, $true)
$PSModuleAutoLoadingPreference = 'None'
try {
  Import-Module ($PSHOME + '\Modules\Microsoft.PowerShell.Utility\Microsoft.PowerShell.Utility.psd1')
  Add-Type -AssemblyName System.Security
  $p = [Console]::In.ReadToEnd() | Microsoft.PowerShell.Utility\ConvertFrom-Json
  $id = [System.Security.Principal.WindowsIdentity]::GetCurrent()
  $sid = $id.User.Value
  $principal = [System.Security.Principal.WindowsPrincipal]::new($id)
  if ($principal.IsInRole([System.Security.Principal.WindowsBuiltInRole]::Administrator) -or $sid -eq 'S-1-5-18' -or $sid -eq 'S-1-5-19' -or $sid -eq 'S-1-5-20') { throw 'identity' }
  if ($p.op -eq 'sid') { [Console]::Out.Write($sid); exit 0 }
  if ($sid -ne $p.sid) { throw 'identity' }
  if ($p.name -cnotmatch '^mairc-spoke-[0-9a-f]{32}$') { throw 'name' }
  $system = 'S-1-5-18'
  $admin = 'S-1-5-32-544'
  # Reject writable or substitutable paths. Administrative control is trusted.
  function Check-Path([string] $path, [bool] $file) {
    $item = if ($file) { [System.IO.FileInfo]::new($path) } else { [System.IO.DirectoryInfo]::new($path) }
    if (-not $item.Exists) { throw 'missing path' }
    $first = $true
    while ($null -ne $item) {
      if (($item.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0) { throw 'reparse' }
      $acl = $item.GetAccessControl([System.Security.AccessControl.AccessControlSections]::Access -bor [System.Security.AccessControl.AccessControlSections]::Owner)
      $owner = $acl.GetOwner([System.Security.Principal.SecurityIdentifier]).Value
      if ($owner -ne $sid -and $owner -ne $system -and $owner -ne $admin) { throw 'owner' }
      foreach ($ace in $acl.GetAccessRules($true, $true, [System.Security.Principal.SecurityIdentifier])) {
        $who = $ace.IdentityReference.Value
        if ($ace.AccessControlType -eq [System.Security.AccessControl.AccessControlType]::Allow -and $who -ne $sid -and $who -ne $system -and $who -ne $admin) {
          # On a directory, create-child alone cannot replace an existing child;
          # DELETE_CHILD, security changes and delete can. Files reject writes.
          $mask = if ($first -and $file) { 0x500D0156 } else { 0x500D0040 }
          if (([int64]$ace.FileSystemRights -band $mask) -ne 0) { throw 'writable path' }
        }
      }
      $item = if ($first -and $file) { $item.Directory } else { $item.Parent }
      $first = $false
    }
  }
  Check-Path $p.binary $true
  Check-Path $p.home $false
  $svc = New-Object -ComObject 'Schedule.Service'
  $svc.Connect()
  $root = $svc.GetFolder('\')
  $folderName = 'mairc-' + $sid
  try { $folder = $root.GetFolder($folderName) } catch {
    if ($_.Exception.HResult -ne -2147024894 -and $_.Exception.HResult -ne -2147024893) { throw }
    if ($p.op -eq 'observe') { [Console]::Out.Write('missing'); exit 0 }
    if ($p.op -ne 'create') { throw }
    $folder = $root.CreateFolder($folderName, ('O:' + $sid + 'D:P(A;;FA;;;SY)(A;;FA;;;' + $sid + ')'))
  }
  function Check-Security([string] $sddl) {
    $sd = [System.Security.AccessControl.CommonSecurityDescriptor]::new($false, $false, $sddl)
    if ($null -eq $sd.Owner -or $sd.Owner.Value -ne $sid -or -not $sd.IsDiscretionaryAclProtected -or $null -eq $sd.DiscretionaryAcl) { throw 'descriptor' }
    $seenUser = $false; $seenSystem = $false
    foreach ($ace in $sd.DiscretionaryAcl) {
      if ($ace -isnot [System.Security.AccessControl.CommonAce] -or $ace.AceQualifier -ne [System.Security.AccessControl.AceQualifier]::AccessAllowed -or $ace.IsInherited) { throw 'ace' }
      if (($ace.AccessMask -band 0x1f01ff) -ne 0x1f01ff) { throw 'incomplete ace' }
      $who = $ace.SecurityIdentifier.Value
      if ($who -eq $sid) { $seenUser = $true }
      elseif ($who -eq $system) { $seenSystem = $true }
      else { throw 'foreign ace' }
    }
    if (-not $seenUser -or -not $seenSystem) { throw 'missing ace' }
  }
  Check-Security ($folder.GetSecurityDescriptor(7))
  # Canonicalize XML after discarding only documented scheduler-generated
  # registration metadata. Keep the URI unless it names exactly this task.
  function Canonical-Definition([string] $text) {
    $settings = [System.Xml.XmlReaderSettings]::new()
    $settings.DtdProcessing = [System.Xml.DtdProcessing]::Prohibit
    $settings.XmlResolver = $null
    $settings.MaxCharactersInDocument = 131072
    $reader = [System.Xml.XmlReader]::Create([System.IO.StringReader]::new($text), $settings)
    try {
      $doc = [System.Xml.XmlDocument]::new()
      $doc.XmlResolver = $null
      $doc.PreserveWhitespace = $false
      $doc.Load($reader)
    } finally { $reader.Dispose() }
    $ns = [System.Xml.XmlNamespaceManager]::new($doc.NameTable)
    $ns.AddNamespace('t', 'http://schemas.microsoft.com/windows/2004/02/mit/task')
    $registrations = $doc.SelectNodes('/t:Task/t:RegistrationInfo', $ns)
    if ($registrations.Count -gt 1) { throw 'registration' }
    if ($registrations.Count -eq 1) {
      $reg = $registrations.Item(0)
      foreach ($field in @('Date', 'Author', 'URI')) {
        $nodes = $reg.SelectNodes(('t:' + $field), $ns)
        if ($nodes.Count -gt 1) { throw 'metadata' }
        if ($nodes.Count -eq 1) {
          $node = $nodes.Item(0)
          if ($node.HasAttributes -or $node.ChildNodes.Count -ne 1 -or $node.FirstChild.NodeType -ne [System.Xml.XmlNodeType]::Text) { throw 'metadata' }
          if ($field -eq 'Author' -and -not [string]::Equals($node.InnerText, $id.Name, [System.StringComparison]::OrdinalIgnoreCase)) { throw 'author' }
          if ($field -eq 'URI' -and -not [string]::Equals($node.InnerText, ('\' + $folderName + '\' + $p.name), [System.StringComparison]::OrdinalIgnoreCase)) { throw 'uri' }
          if ($field -eq 'Date') { $date = [DateTimeOffset]::MinValue; if (-not [DateTimeOffset]::TryParse($node.InnerText, [ref]$date)) { throw 'date' } }
          $null = $reg.RemoveChild($node)
        }
      }
      if (-not $reg.HasChildNodes -and -not $reg.HasAttributes) { $null = $reg.ParentNode.RemoveChild($reg) }
    }
    $transform = [System.Security.Cryptography.Xml.XmlDsigC14NTransform]::new()
    $transform.LoadInput($doc)
    $stream = $transform.GetOutput()
    try { $memory = [System.IO.MemoryStream]::new(); $stream.CopyTo($memory); return [Convert]::ToBase64String($memory.ToArray()) }
    finally { $stream.Dispose(); if ($null -ne $memory) { $memory.Dispose() } }
  }
  $expected = $svc.NewTask(0)
  $expected.XmlText = $p.xml
  $expectedXml = $expected.XmlText
  $task = $null
  try { $task = $folder.GetTask($p.name) } catch { if ($_.Exception.HResult -ne -2147024894) { throw } }
  if ($p.op -eq 'observe') {
    if ($null -eq $task) { [Console]::Out.Write('missing'); exit 0 }
  } elseif ($p.op -eq 'create') {
    if ($null -ne $task) { throw 'conflict' }
    $task = $folder.RegisterTask($p.name, $p.xml, 2, $sid, $null, 3, ('O:' + $sid + 'D:P(A;;FA;;;SY)(A;;FA;;;' + $sid + ')'))
  } elseif ($null -eq $task) { throw 'missing' }
  if ($null -ne $task) {
    Check-Security ($task.GetSecurityDescriptor(7))
    if ((Canonical-Definition $task.Definition.XmlText) -cne (Canonical-Definition $expectedXml)) { throw 'definition' }
  }
  switch ($p.op) {
    'observe' { if ($task.State -eq 4) { [Console]::Out.Write('running') } else { [Console]::Out.Write('stopped') } }
    'create' { [Console]::Out.Write('ok') }
    'start' { $null = $task.Run($null); [Console]::Out.Write('ok') }
    'stop' { $task.Stop(0); [Console]::Out.Write('ok') }
    'delete' { $folder.DeleteTask($p.name, 0); [Console]::Out.Write('ok') }
    default { throw 'operation' }
  }
} catch { [Console]::Error.Write('spoke service unavailable or conflicting'); exit 1 }
"#;

#[cfg(windows)]
struct NativeManager;

#[cfg(windows)]
impl NativeManager {
    fn call(op: &str, spec: Option<&Spec>) -> Result<String> {
        let request = match spec {
            Some(s) => {
                serde_json::json!({"op":op,"sid":s.sid,"name":s.name,"xml":s.xml,"binary":s.binary,"home":s.home})
            }
            None => serde_json::json!({"op":op}),
        };
        let input = serde_json::to_vec(&request).map_err(|_| UNAVAILABLE)?;
        let output = run_powershell(SCRIPT, input, std::time::Duration::from_secs(15))?;
        String::from_utf8(output).map_err(|_| UNAVAILABLE)
    }

    /// Resolve the current interactive token's SID without trusting environment variables.
    fn current_sid() -> Result<String> {
        let sid = Self::call("sid", None)?;
        if sid_valid(&sid) {
            Ok(sid)
        } else {
            Err(UNAVAILABLE)
        }
    }
}

#[cfg(windows)]
impl Manager for NativeManager {
    fn observe(&mut self, spec: &Spec) -> Result<Option<Observation>> {
        match Self::call("observe", Some(spec))?.as_str() {
            "missing" => Ok(None),
            state @ ("running" | "stopped") => Ok(Some(Observation {
                folder_private: true,
                task_private: true,
                owner_current_user: true,
                definition_matches: true,
                running: state == "running",
            })),
            _ => Err(UNAVAILABLE),
        }
    }
    fn create_new(&mut self, spec: &Spec) -> Result<()> {
        self.action("create", spec)
    }
    fn start(&mut self, spec: &Spec) -> Result<()> {
        self.action("start", spec)
    }
    fn stop(&mut self, spec: &Spec) -> Result<()> {
        self.action("stop", spec)
    }
    fn delete(&mut self, spec: &Spec) -> Result<()> {
        self.action("delete", spec)
    }
}

#[cfg(windows)]
impl NativeManager {
    fn action(&mut self, op: &str, spec: &Spec) -> Result<()> {
        if Self::call(op, Some(spec))? == "ok" {
            Ok(())
        } else {
            Err(UNAVAILABLE)
        }
    }
}

/// Return the proposed XML for the current user without contacting Task Scheduler.
#[cfg(windows)]
pub(super) fn render(binary: &Path, home: &Path) -> Result<String> {
    Ok(definition(&NativeManager::current_sid()?, binary, home)?.xml)
}

/// Staging-only installation. The caller must persist the private spoke role first.
#[cfg(windows)]
pub(super) fn stage_install(binary: &Path, home: &Path) -> Result<()> {
    let spec = definition(&NativeManager::current_sid()?, binary, home)?;
    install(&mut NativeManager, &spec)
}

/// Staging-only local scheduler status; this is not a network-health check.
#[cfg(windows)]
pub(super) fn stage_status(binary: &Path, home: &Path) -> Result<bool> {
    let spec = definition(&NativeManager::current_sid()?, binary, home)?;
    status(&mut NativeManager, &spec)
}

/// Staging-only removal; the caller retains the spoke role and profile.
#[cfg(windows)]
pub(super) fn stage_remove(binary: &Path, home: &Path) -> Result<()> {
    let spec = definition(&NativeManager::current_sid()?, binary, home)?;
    remove(&mut NativeManager, &spec)
}

/// Resolve the system PowerShell executable without using environment search paths.
#[cfg(windows)]
pub(super) fn manager_path() -> Result<std::path::PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;
    let mut buffer = vec![0u16; 32768];
    // Windows supplies this directory; never search the environment PATH.
    let len = unsafe { GetSystemDirectoryW(buffer.as_mut_ptr(), buffer.len() as u32) } as usize;
    if len == 0 || len >= buffer.len() {
        return Err(UNAVAILABLE);
    }
    buffer.truncate(len);
    let system = std::path::PathBuf::from(std::ffi::OsString::from_wide(&buffer));
    let executable = system.join(r"WindowsPowerShell\v1.0\powershell.exe");
    Ok(executable)
}

// The fixed script consumes bounded stdin and emits a bounded reply. Separate
// pipe threads avoid deadlock while the parent enforces a process deadline.
#[cfg(windows)]
fn run_powershell(script: &str, input: Vec<u8>, timeout: std::time::Duration) -> Result<Vec<u8>> {
    use std::io::{Read, Write};
    use std::process::{Child, Command, Stdio};
    use std::time::{Duration, Instant};

    if input.len() > 65536 {
        return Err(UNAVAILABLE);
    }
    let deadline = Instant::now() + timeout;
    let executable = manager_path()?;
    let system = executable.ancestors().nth(3).ok_or(UNAVAILABLE)?;
    struct Reap(Child);
    impl Drop for Reap {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let child = Command::new(&executable)
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .env_clear()
        .env("SystemRoot", system.parent().ok_or(UNAVAILABLE)?)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| UNAVAILABLE)?;
    let mut child = Reap(child);
    let mut stdin = child.0.stdin.take().ok_or(UNAVAILABLE)?;
    let stdout = child.0.stdout.take().ok_or(UNAVAILABLE)?;
    let reader = std::thread::Builder::new()
        .spawn(move || {
            let mut bytes = Vec::new();
            stdout.take(257).read_to_end(&mut bytes).map(|_| bytes)
        })
        .map_err(|_| UNAVAILABLE)?;
    let writer = match std::thread::Builder::new().spawn(move || stdin.write_all(&input)) {
        Ok(thread) => thread,
        Err(_) => {
            let _ = child.0.kill();
            let _ = child.0.wait();
            let _ = reader.join();
            return Err(UNAVAILABLE);
        }
    };
    let exit = loop {
        match child.0.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(25)),
            _ => {
                let _ = child.0.kill();
                let _ = child.0.wait();
                break None;
            }
        }
    };
    let written = writer.join().map_err(|_| UNAVAILABLE)?;
    let bytes = reader
        .join()
        .map_err(|_| UNAVAILABLE)?
        .map_err(|_| UNAVAILABLE)?;
    written.map_err(|_| UNAVAILABLE)?;
    // A timeout or an unreadable exit status tells us nothing about the
    // registered definition. The operator must inspect it before retrying.
    if !exit.ok_or(UNAVAILABLE)?.success() || bytes.len() > 256 {
        return Err(CONFLICT);
    }
    Ok(bytes)
}

#[cfg(all(test, windows))]
mod parser_tests {
    use super::*;

    // This parser test starts only PowerShell and the XML library. It never
    // connects to Task Scheduler or executes the management script.
    const VALIDATOR: &str = r#"
$ErrorActionPreference = 'Stop'
[Console]::InputEncoding = [System.Text.UTF8Encoding]::new($false, $true)
Import-Module ($PSHOME + '\Modules\Microsoft.PowerShell.Utility\Microsoft.PowerShell.Utility.psd1')
Add-Type -AssemblyName System.Security
$x = [Console]::In.ReadToEnd() | Microsoft.PowerShell.Utility\ConvertFrom-Json
$tokens = $null; $errors = $null
$ast = [System.Management.Automation.Language.Parser]::ParseInput($x.script, [ref]$tokens, [ref]$errors)
if ($errors.Count -ne 0) { exit 1 }
$tokens = $null; $errors = $null
$null = [System.Management.Automation.Language.Parser]::ParseInput('if (', [ref]$tokens, [ref]$errors)
if ($errors.Count -eq 0) { exit 2 }
$node = $ast.Find({ param($n) $n -is [System.Management.Automation.Language.FunctionDefinitionAst] -and $n.Name -ceq 'Canonical-Definition' }, $true)
if ($null -eq $node) { exit 3 }
. ([scriptblock]::Create($node.Extent.Text))
$id = @{ Name = 'EXAMPLE\tester' }
$folderName = 'mairc-S-1-5-21-1-2-3-1001'
$p = @{ name = $x.name }
$original = Canonical-Definition $x.xml
$doc = [System.Xml.XmlDocument]::new()
$doc.XmlResolver = $null
$doc.LoadXml($x.xml)
$ns = $doc.DocumentElement.NamespaceURI
$info = $doc.CreateElement('RegistrationInfo', $ns)
foreach ($item in @(@('Author', $id.Name), @('Date', '2026-01-01T00:00:00Z'), @('URI', ('\' + $folderName + '\' + $x.name)))) {
  $element = $doc.CreateElement($item[0], $ns)
  $element.InnerText = $item[1]
  $null = $info.AppendChild($element)
}
$null = $doc.DocumentElement.PrependChild($info)
if ((Canonical-Definition $doc.OuterXml) -cne $original) { exit 4 }
$nsmanager = [System.Xml.XmlNamespaceManager]::new($doc.NameTable)
$nsmanager.AddNamespace('t', $ns)
$doc.SelectSingleNode('/t:Task/t:Actions/t:Exec/t:Arguments', $nsmanager).InnerText = 'spoke C:\foreign'
if ((Canonical-Definition $doc.OuterXml) -ceq $original) { exit 5 }
$doc.SelectSingleNode('/t:Task/t:RegistrationInfo/t:URI', $nsmanager).InnerText = '\foreign\task'
try { $null = Canonical-Definition $doc.OuterXml; exit 6 } catch { }
try { $null = Canonical-Definition '<!DOCTYPE x [<!ENTITY e SYSTEM "file:///C:/secret">]><x>&e;</x>'; exit 7 } catch { }
[Console]::Out.Write('ok')
"#;

    #[test]
    fn fixed_script_parses_and_normalizes_synthetic_task_without_com() {
        let spec = definition(
            "S-1-5-21-1-2-3-1001",
            Path::new(r"C:\Apps\mairc-net.exe"),
            Path::new(r"C:\Users\Example\mairc"),
        )
        .unwrap();
        let input = serde_json::to_vec(
            &serde_json::json!({"script":SCRIPT,"xml":spec.xml,"name":spec.name}),
        )
        .unwrap();
        // A cold PowerShell launch under a parallel CI workload can exhaust
        // the manager's deadline. This test only checks parsing and XML.
        let parsed = run_powershell(VALIDATOR, input, std::time::Duration::from_secs(60));
        assert_eq!(parsed.unwrap(), b"ok");
    }
}
