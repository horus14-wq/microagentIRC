//! Manage one installation target and its original contents across updates and removal.
//! Write beside the resolved destination and rename to preserve symbolic links.

use std::io::Write;
use std::path::{Path, PathBuf};

use super::block;
use super::json;
use super::managed::{self, Mode};
use super::ordered::{self, Kind, Node};
use super::{
    CREATED_SUFFIX, FileSpec, MADE_FILE, backup, backup_file, join, parent_dir, prune_dirs,
    top_missing,
};

/// LoadError is target.load's failure: the file is not JSON (errNotJSON) or
/// could not be read.
#[derive(Debug)]
pub(crate) enum LoadError {
    NotJson,
    Io,
}

/// target is one file the installer may change.
pub(crate) struct Target {
    pub path: String,
    pub spec: FileSpec,
    /// The parsed document, for the JSON format.
    pub root: Option<Node>,
    /// The file as read (empty when missing).
    pub raw: Vec<u8>,
    /// The file as it will be written (None deletes, for the file format).
    pub out: Option<Vec<u8>>,
    pub existed: bool,
    /// Permission bits to write back (0600 for a new file).
    pub mode: u32,
    /// Where the bytes are written: path with symlinks resolved (dotfile
    /// managers link configs).
    pub dest: String,
    /// mairc's backup directory ("" for none; see backup_root).
    pub backups: String,
    /// uninstall: the file is a stub mairc created, and is deleted.
    pub remove: bool,
}

impl Target {
    pub(crate) fn new(spec: FileSpec, backups: &str) -> Self {
        Self {
            path: spec.path.clone(),
            spec,
            root: None,
            raw: Vec::new(),
            out: None,
            existed: false,
            mode: 0,
            dest: String::new(),
            backups: backups.to_string(),
            remove: false,
        }
    }

    /// outBytes is the file content as it will be written; empty when None.
    pub(crate) fn out_bytes(&self) -> &[u8] {
        self.out.as_deref().unwrap_or(&[])
    }

    /// load reads the file. A missing file is empty (an empty object for
    /// JSON); a JSON file that is not a JSON object is NotJson. Text formats
    /// are kept as bytes: their writer never re-encodes the user's content.
    pub(crate) fn load(&mut self) -> Result<(), LoadError> {
        self.dest = self.path.clone();
        let md = match std::fs::metadata(&self.path) {
            Ok(md) => md,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                self.mode = 0o600;
                if self.spec.format == super::Format::Json {
                    self.root = Some(Node::new(Kind::Object));
                }
                return Ok(());
            }
            Err(_) => return Err(LoadError::Io),
        };
        let raw = std::fs::read(&self.path).map_err(|_| LoadError::Io)?;
        if self.spec.format == super::Format::Json {
            let root = ordered::parse(&raw).ok_or(LoadError::NotJson)?;
            if root.kind != Kind::Object {
                return Err(LoadError::NotJson);
            }
            self.root = Some(root);
        }
        self.raw = raw;
        self.existed = true;
        self.mode = perm_mode(&md);
        // A symlinked config is changed where it lives: renaming over the link
        // would replace it with a plain file.
        let resolved = std::fs::canonicalize(&self.path).map_err(|_| LoadError::Io)?;
        self.dest = resolved.to_string_lossy().into_owned();
        Ok(())
    }

    /// The strongest mode recorded in any entry this file owns.
    pub(super) fn managed_mode(&self, family: &str) -> Mode {
        if let Some(root) = &self.root {
            return json::managed_mode(root, &self.spec, family);
        }
        self.spec.block.as_ref().map_or(Mode::Legacy, |block| {
            managed::block_mode(&self.raw, block, family)
        })
    }

    /// Apply the file writer and retain a managed tag when requested.
    pub(super) fn apply_mode(
        &mut self,
        binary: &str,
        uninstall: bool,
        argument: Option<&str>,
    ) -> (bool, String) {
        match self.spec.format {
            super::Format::Json => {
                let root = self.root.as_mut().expect("json target has a root");
                let (edited, ok) = json::apply_json(root, &self.spec, binary, uninstall, argument);
                if !ok {
                    return (
                        false,
                        format!("cannot parse {}: fix it or use --print", self.path),
                    );
                }
                self.out = Some(root.render());
                (edited, String::new())
            }
            super::Format::Block => {
                let Some(b) = &self.spec.block else {
                    return (
                        false,
                        format!("cannot parse {}: unknown format block", self.path),
                    );
                };
                let tagged;
                let spec = if let Some(argument) = argument {
                    let body = managed::block(b, binary, argument);
                    tagged = super::BlockSpec {
                        begin: b.begin.clone(),
                        end: b.end.clone(),
                        conflicts: b.conflicts.clone(),
                        plugin: b.plugin,
                        body: Box::new(move |_| body.clone()),
                    };
                    &tagged
                } else {
                    b
                };
                let (out, edited, problem) = block::apply_block(&self.raw, spec, binary, uninstall);
                if !problem.is_empty() {
                    return (false, format!("{} {}", self.path, problem));
                }
                self.out = Some(out);
                (edited, String::new())
            }
            super::Format::File => {
                self.out = self.whole_file(uninstall);
                let same = self.raw == self.out_bytes();
                (self.existed != self.out.is_some() || !same, String::new())
            }
        }
    }

    /// wholeFile is what a file mairc owns whole should hold after the run;
    /// None means no file. Install writes mairc's content over whatever is
    /// there: the file sits in a folder named for mairc, and an original that
    /// was there before is backed up once (store). Uninstall removes a file
    /// mairc created, puts back the backed-up original of one it replaced,
    /// and leaves one it never changed as it is.
    fn whole_file(&self, uninstall: bool) -> Option<Vec<u8>> {
        if !uninstall {
            return Some(self.spec.content.clone().into_bytes());
        }
        if !self.existed || self.created() {
            return None;
        }
        if !self.backups.is_empty() {
            let backup = backup_file(&self.backups, &self.path);
            if let Ok(original) = std::fs::read(&backup) {
                return Some(original);
            }
        }
        Some(self.raw.clone())
    }

    /// store writes atomically: a temporary file in the same directory, the
    /// original mode (0600 for a new file), and a rename over the target. A
    /// symlinked file is written at its resolved destination (dest), so the
    /// link stays a link. With keep (install), the first change of an existing
    /// file first copies the original into mairc's backup directory, and a
    /// file mairc creates is noted there, with the directories it made for
    /// it, so uninstall can remove it again.
    pub(crate) fn store(&mut self, keep: bool) -> std::io::Result<()> {
        let dest = self.destination();
        let dest_path = PathBuf::from(&dest);
        let dir = dest_path
            .parent()
            .map(|p| p.to_path_buf())
            .unwrap_or_else(|| PathBuf::from("."));
        let mut made = String::new();
        if !self.existed {
            made = top_missing(&dir.to_string_lossy());
            crate::create_dirs(&dir, 0o700)?;
        }
        if keep && !self.backups.is_empty() {
            let r = if !self.existed {
                self.write_backup(
                    &format!("{}{}", self.path, CREATED_SUFFIX),
                    made.as_bytes(),
                    0o600,
                )
            } else if !self.created() {
                self.write_backup(&self.path, &self.raw, self.mode)
            } else {
                Ok(())
            };
            r?;
        }
        // A unique temp name beside the target (Go's os.CreateTemp pattern
        // ".<base>.mairc-*").
        let base = dest_path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let out = self.out_bytes();
        let (mut tmp_file, tmp_path) = loop {
            let name = format!(
                ".{}.mairc-{:08x}{:08x}",
                base,
                std::process::id(),
                rand::random::<u32>()
            );
            let candidate = dir.join(name);
            match new_private_file(&candidate) {
                Ok(f) => break (f, candidate),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        };
        let result = (|| -> std::io::Result<()> {
            tmp_file.write_all(out)?;
            set_mode_file(&tmp_file, self.mode)?;
            tmp_file.sync_all()?;
            drop(tmp_file);
            std::fs::rename(&tmp_path, &dest_path)?;
            Ok(())
        })();
        if result.is_err() {
            let _ = std::fs::remove_file(&tmp_path);
        }
        result
    }

    fn destination(&self) -> String {
        if self.dest.is_empty() {
            self.path.clone()
        } else {
            self.dest.clone()
        }
    }

    /// created reports whether mairc created this file (and the user has not
    /// had it backed up as their own since).
    pub(crate) fn created(&self) -> bool {
        if self.backups.is_empty() {
            return false;
        }
        let mark = format!(
            "{}{}",
            backup_file(&self.backups, &self.path),
            CREATED_SUFFIX
        );
        Path::new(&mark).exists()
    }

    /// empty reports whether the file as it will be written holds nothing: an
    /// empty JSON object, or only whitespace.
    pub(crate) fn empty(&self) -> bool {
        if self.spec.format == super::Format::Json {
            return self
                .root
                .as_ref()
                .map(|r| r.kind == Kind::Object && r.keys.is_empty())
                .unwrap_or(false);
        }
        // strings.TrimSpace: Unicode whitespace, both ends.
        String::from_utf8_lossy(self.out_bytes()).trim().is_empty()
    }

    /// removeStub deletes a file mairc created, and the directories mairc
    /// made for it once they are empty.
    pub(crate) fn remove_stub(&mut self) -> std::io::Result<()> {
        let dest = self.destination();
        match std::fs::remove_file(&dest) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        self.prune_made();
        Ok(())
    }

    /// pruneMade removes the directories mairc made for a file it created,
    /// from the file's own up to the first one it made, while they are empty.
    pub(crate) fn prune_made(&mut self) {
        let mark = format!(
            "{}{}",
            backup_file(&self.backups, &self.path),
            CREATED_SUFFIX
        );
        if let Ok(made) = std::fs::read_to_string(&mark)
            && !made.is_empty()
        {
            prune_dirs(&parent_dir(&self.path), &made);
        }
    }

    /// writeBackup writes content once at the backup of name; an existing
    /// backup is never overwritten.
    fn write_backup(&self, name: &str, content: &[u8], mode: u32) -> std::io::Result<()> {
        let path = backup_file(&self.backups, name);
        let dir = parent_dir(&path);
        let made = top_missing(&self.backups);
        if !made.is_empty() {
            crate::create_dirs(Path::new(&self.backups), 0o700)?;
            // The directories made for the backup directory itself, so the
            // last uninstall removes them too.
            let made_path = join(&[&self.backups, MADE_FILE]);
            backup(Path::new(&made_path), made.as_bytes(), 0o600)?;
        }
        crate::create_dirs(Path::new(&dir), 0o700)?;
        backup(Path::new(&path), content, mode)
    }

    /// dropBackup removes the file's backup and created mark, then every
    /// directory of the backup tree that is now empty, the backup directory
    /// itself (and those made for it) included.
    pub(crate) fn drop_backup(&mut self) {
        if self.backups.is_empty() {
            return;
        }
        let path = backup_file(&self.backups, &self.path);
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(format!("{path}{CREATED_SUFFIX}"));
        prune_dirs(&parent_dir(&path), &self.backups);
        let entries = match std::fs::read_dir(&self.backups) {
            Ok(e) => e,
            Err(_) => return,
        };
        let names: Vec<String> = entries
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        if names.len() != 1 || names[0] != MADE_FILE {
            return;
        }
        let made_path = join(&[&self.backups, MADE_FILE]);
        let Ok(made) = std::fs::read_to_string(&made_path) else {
            return;
        };
        if std::fs::remove_file(&made_path).is_err() {
            return;
        }
        prune_dirs(&self.backups, &made);
    }
}

/// permMode is info.Mode().Perm(): the permission bits only.
#[cfg(unix)]
fn perm_mode(md: &std::fs::Metadata) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    md.permissions().mode() & 0o777
}

#[cfg(windows)]
fn perm_mode(md: &std::fs::Metadata) -> u32 {
    if md.permissions().readonly() {
        0o444
    } else {
        0o666
    }
}

#[cfg(not(any(unix, windows)))]
fn perm_mode(_md: &std::fs::Metadata) -> u32 {
    0o600
}

/// Keep configuration private from the first write, even in a shared project folder.
fn new_private_file(path: &Path) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)
}

/// setModeFile applies Go's Chmod semantics to an open file: exact permission
/// bits on unix; the read-only attribute on Windows.
#[cfg(unix)]
fn set_mode_file(f: &std::fs::File, mode: u32) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    f.set_permissions(std::fs::Permissions::from_mode(mode))
}

#[cfg(windows)]
fn set_mode_file(f: &std::fs::File, mode: u32) -> std::io::Result<()> {
    let mut p = f.metadata()?.permissions();
    p.set_readonly(mode & 0o222 == 0);
    f.set_permissions(p)
}

#[cfg(not(any(unix, windows)))]
fn set_mode_file(_f: &std::fs::File, _mode: u32) -> std::io::Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::ordered;
    use super::super::{CREATED_SUFFIX, EntrySpec, FileSpec, Format, backup_file, join};
    use super::*;

    fn json_spec(path: &std::path::Path) -> FileSpec {
        FileSpec {
            path: path.to_string_lossy().into_owned(),
            format: Format::Json,
            content: String::new(),
            server: Some(EntrySpec {
                key_path: vec!["mcpServers".to_string()],
                name: "mairc".to_string(),
                value: |b| ordered::object(&[("command", ordered::str_node(b))]),
                legacy: None,
            }),
            named_hook: false,
            hooks: None,
            block: None,
            notice: String::new(),
        }
    }

    fn new_target(spec: FileSpec, backups: &str) -> Target {
        Target::new(spec, backups)
    }

    #[test]
    #[cfg(unix)]
    fn replacement_and_backup_paths_are_private_at_creation() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let temp = new_private_file(&home.join("pending")).unwrap();
        assert_eq!(temp.metadata().unwrap().permissions().mode() & 0o777, 0o600);
        let backups = home.join("state/backup").to_string_lossy().into_owned();
        let cfg = home.join("client/profile/settings.json");
        let mut t = new_target(json_spec(&cfg), &backups);
        t.load().unwrap();
        assert!(t.apply_mode("/bin/mairc", false, None).0);
        t.store(true).unwrap();
        let receipt = backup_file(&backups, &cfg.to_string_lossy()) + CREATED_SUFFIX;
        for file in [cfg.as_path(), Path::new(&receipt)] {
            assert_eq!(file.metadata().unwrap().permissions().mode() & 0o777, 0o600);
            for dir in file.ancestors().skip(1).take_while(|path| path != &home) {
                assert_eq!(dir.metadata().unwrap().permissions().mode() & 0o777, 0o700);
            }
        }
    }

    #[test]
    fn store_creates_file_with_backup_markers() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let backups = home.join("bk").to_string_lossy().into_owned();
        let cfg = home.join(".claude.json");
        let mut t = new_target(json_spec(&cfg), &backups);
        t.load().unwrap();
        assert!(!t.existed);
        let (edited, problem) = t.apply_mode("/bin/mairc", false, None);
        assert!(problem.is_empty() && edited);
        t.store(true).unwrap();
        let text = std::fs::read_to_string(&cfg).unwrap();
        assert!(text.contains("\"mairc\""), "{text}");
        // created marker exists; content is the topmost missing dir
        let mark = backup_file(&backups, &cfg.to_string_lossy()) + CREATED_SUFFIX;
        assert!(std::path::Path::new(&mark).exists(), "{mark}");
        // new file mode is 0600
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&cfg).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
    }

    #[test]
    fn existing_file_is_backed_up_once_and_restored() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let backups = home.join("bk").to_string_lossy().into_owned();
        let cfg = home.join("cfg.json");
        let original = b"{\"keep\":true}\n";
        std::fs::write(&cfg, original).unwrap();
        let mut t = new_target(json_spec(&cfg), &backups);
        t.load().unwrap();
        assert!(t.existed);
        let (edited, _) = t.apply_mode("/bin/mairc", false, None);
        assert!(edited);
        t.store(true).unwrap();
        // backup holds the original bytes
        let bpath = backup_file(&backups, &cfg.to_string_lossy());
        assert_eq!(std::fs::read(&bpath).unwrap(), original);
        // second install does not overwrite the backup
        let mut t2 = new_target(json_spec(&cfg), &backups);
        t2.load().unwrap();
        t2.apply_mode("/bin/mairc", false, None);
        t2.store(true).unwrap();
        assert_eq!(std::fs::read(&bpath).unwrap(), original);
        // uninstall restores
        let mut t3 = new_target(json_spec(&cfg), &backups);
        t3.load().unwrap();
        let (e3, p3) = t3.apply_mode("/bin/mairc", true, None);
        assert!(p3.is_empty() && e3);
        t3.store(false).unwrap();
        assert_eq!(std::fs::read(&cfg).unwrap(), original);
    }

    #[test]
    fn uninstall_removes_created_stub_and_dirs() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let backups = home.join("bk").to_string_lossy().into_owned();
        let dir = home.join("deep/nested");
        std::fs::create_dir_all(&dir).unwrap();
        let cfg = dir.join("new.json");
        // install creates it
        let mut t = new_target(json_spec(&cfg), &backups);
        t.load().unwrap();
        t.apply_mode("/bin/mairc", false, None);
        t.store(true).unwrap();
        assert!(cfg.exists());
        // uninstall marks it a stub and removes file + made dirs
        let mut t2 = new_target(json_spec(&cfg), &backups);
        t2.load().unwrap();
        let (e2, _) = t2.apply_mode("/bin/mairc", true, None);
        assert!(e2);
        assert!(t2.empty());
        t2.remove = true;
        t2.remove_stub().unwrap();
        assert!(!cfg.exists());
        assert!(!dir.exists() || std::fs::read_dir(&dir).unwrap().next().is_none());
    }

    #[test]
    fn backup_file_flattens_volume() {
        assert_eq!(
            backup_file("/bk", "/home/u/.claude.json"),
            join(&["/bk", "home/u/.claude.json"])
        );
        // windows path on unix host: volume_name is "" so the whole path is
        // kept with separators mapped by join (documented platform behavior)
        let _ = backup_file("/bk", "C:\\x\\y");
    }

    #[test]
    fn invalid_json_is_notjson() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = tmp.path().join("bad.json");
        std::fs::write(&cfg, "{oops").unwrap();
        let mut t = new_target(json_spec(&cfg), "");
        assert!(matches!(t.load(), Err(LoadError::NotJson)));
        let cfg2 = tmp.path().join("arr.json");
        std::fs::write(&cfg2, "[1]").unwrap();
        let mut t2 = new_target(json_spec(&cfg2), "");
        assert!(matches!(t2.load(), Err(LoadError::NotJson)));
        let cfg3 = tmp.path().join("missing.json");
        let mut t3 = new_target(json_spec(&cfg3), "");
        t3.load().unwrap();
        assert!(!t3.existed);
    }

    #[cfg(unix)]
    #[test]
    fn symlink_writes_through_to_target() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let real = home.join("real.json");
        let link = home.join("link.json");
        std::fs::write(&real, "{}").unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let backups = home.join("bk").to_string_lossy().into_owned();
        let mut t = new_target(json_spec(&link), &backups);
        t.load().unwrap();
        assert!(t.existed);
        assert_eq!(t.dest, real.canonicalize().unwrap().to_string_lossy());
        t.apply_mode("/bin/mairc", false, None);
        t.store(true).unwrap();
        // link still a link; real file has the entry
        assert!(link.symlink_metadata().unwrap().file_type().is_symlink());
        assert!(std::fs::read_to_string(&real).unwrap().contains("mairc"));
    }
}
