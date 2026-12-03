use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, bail};
use serde_json::{Value, json};

use crate::domain::tool::{Tool, ToolDefinition};

struct Workspace {
    path: PathBuf,
    // Retain the directory itself, not just its name, across the security check
    // and the operation. If it cannot be pinned, require approval instead.
    #[cfg(target_os = "linux")]
    directory: Option<File>,
}

impl Workspace {
    fn new(path: PathBuf) -> Self {
        #[cfg(target_os = "linux")]
        let directory = open_workspace(&path).ok();
        Self {
            path,
            #[cfg(target_os = "linux")]
            directory,
        }
    }

    fn approved_open(&self, path: &str, write: bool) -> anyhow::Result<File> {
        let path = Path::new(path);
        let path = if path.is_absolute() { path.to_path_buf() } else { self.path.join(path) };
        OpenOptions::new().read(true).write(write).open(&path)
            .with_context(|| format!("failed to open {}", path.display()))
    }

    #[cfg(target_os = "linux")]
    fn open_without_approval(&self, path: &str, write: bool) -> Option<anyhow::Result<File>> {
        use std::os::fd::AsRawFd;
        let path = Path::new(path);
        let relative = if path.is_absolute() {
            path.strip_prefix(&self.path).ok()?
        } else {
            path
        };
        let directory = self.directory.as_ref()?;
        let flags = if write { libc::O_RDWR } else { libc::O_RDONLY };
        match open_beneath(directory.as_raw_fd(), relative, flags | libc::O_NONBLOCK | libc::O_NOCTTY, false) {
            Ok(file) => Some(Ok(file)),
            // These errors mean the kernel could not establish containment or
            // cannot enforce the requested resolution policy. Do not fall back
            // to a path-based open without asking the user.
            Err(err) if matches!(err.raw_os_error(),
                Some(libc::EXDEV | libc::ELOOP | libc::EAGAIN | libc::ENOSYS | libc::EINVAL | libc::E2BIG | libc::EPERM)) => None,
            Err(err) => Some(Err(err).with_context(|| format!("failed to open {}", path.display()))),
        }
    }

    #[cfg(not(target_os = "linux"))]
    fn open_without_approval(&self, _path: &str, _write: bool) -> Option<anyhow::Result<File>> {
        None
    }
}

#[cfg(target_os = "linux")]
fn open_beneath(directory: std::os::fd::RawFd, path: &Path, flags: libc::c_int, no_symlinks: bool) -> std::io::Result<File> {
    use std::ffi::CString;
    use std::os::fd::FromRawFd;
    use std::os::unix::ffi::OsStrExt;

    #[repr(C)]
    struct OpenHow { flags: u64, mode: u64, resolve: u64 }
    const RESOLVE_NO_MAGICLINKS: u64 = 0x02;
    const RESOLVE_NO_SYMLINKS: u64 = 0x04;
    const RESOLVE_BENEATH: u64 = 0x08;
    let path = if path.as_os_str().is_empty() { Path::new(".") } else { path };
    let path = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "path contains a NUL byte"))?;
    let how = OpenHow {
        flags: (flags | libc::O_CLOEXEC) as u64,
        mode: 0,
        resolve: RESOLVE_BENEATH | RESOLVE_NO_MAGICLINKS | if no_symlinks { RESOLVE_NO_SYMLINKS } else { 0 },
    };
    let fd = unsafe { libc::syscall(libc::SYS_openat2, directory, path.as_ptr(), &how, std::mem::size_of::<OpenHow>()) };
    if fd < 0 { Err(std::io::Error::last_os_error()) } else { Ok(unsafe { File::from_raw_fd(fd as _) }) }
}

#[cfg(target_os = "linux")]
fn open_workspace(path: &Path) -> std::io::Result<File> {
    use std::os::fd::AsRawFd;
    let root = File::open("/")?;
    let relative = path.strip_prefix("/").map_err(|_| std::io::Error::new(
        std::io::ErrorKind::InvalidInput, "workspace must be an absolute path",
    ))?;
    open_beneath(root.as_raw_fd(), relative, libc::O_PATH | libc::O_DIRECTORY, true)
}

fn parse_arguments<'a>(arguments: &'a Value, edit: bool) -> anyhow::Result<(&'a str, Option<(&'a str, &'a str)>)> {
    let object = arguments.as_object().context("file tool arguments must be an object")?;
    let expected = if edit { 3 } else { 1 };
    if object.len() != expected { bail!("unexpected or missing file tool arguments"); }
    let path = object.get("path").and_then(Value::as_str).context("path must be a string")?;
    if path.is_empty() { bail!("path must not be empty"); }
    let replacement = if edit {
        let old = object.get("old_text").and_then(Value::as_str).context("old_text must be a string")?;
        let new = object.get("new_text").and_then(Value::as_str).context("new_text must be a string")?;
        if old.is_empty() { bail!("old_text must not be empty"); }
        Some((old, new))
    } else { None };
    Ok((path, replacement))
}

fn operate(mut file: File, replacement: Option<(&str, &str)>) -> anyhow::Result<String> {
    if !file.metadata().context("failed to inspect file")?.is_file() {
        bail!("path is not a regular file");
    }
    let mut content = String::new();
    file.read_to_string(&mut content).context("failed to read text file")?;
    let Some((old, new)) = replacement else { return Ok(content); };
    let Some(start) = content.find(old) else { bail!("old_text was not found"); };
    let next_char = content[start..].chars().next().unwrap().len_utf8();
    if content[start + next_char..].contains(old) { bail!("old_text must occur exactly once"); }
    content.replace_range(start..start + old.len(), new);
    file.seek(SeekFrom::Start(0)).context("failed to seek in file")?;
    file.write_all(content.as_bytes()).context("failed to write file")?;
    file.set_len(content.len() as u64).context("failed to truncate file")?;
    Ok("File updated successfully.".into())
}

pub struct ReadTool { workspace: Workspace }
pub struct EditTool { workspace: Workspace }

impl ReadTool {
    pub fn new(workspace: PathBuf) -> Self { Self { workspace: Workspace::new(workspace) } }
}
impl EditTool {
    pub fn new(workspace: PathBuf) -> Self { Self { workspace: Workspace::new(workspace) } }
}

fn definition(name: &str, description: &str, edit: bool) -> ToolDefinition {
    let parameters = if edit {
        json!({"type": "object", "properties": {
            "path": {"type": "string"}, "old_text": {"type": "string"}, "new_text": {"type": "string"}
        }, "required": ["path", "old_text", "new_text"], "additionalProperties": false})
    } else {
        json!({"type": "object", "properties": {"path": {"type": "string"}},
            "required": ["path"], "additionalProperties": false})
    };
    ToolDefinition { name: name.into(), description: description.into(), parameters }
}

fn execute(workspace: &Workspace, arguments: &Value, edit: bool) -> anyhow::Result<String> {
    let (path, replacement) = parse_arguments(arguments, edit)?;
    operate(workspace.approved_open(path, edit)?, replacement)
}

fn execute_without_approval(workspace: &Workspace, arguments: &Value, edit: bool) -> Option<anyhow::Result<String>> {
    let (path, replacement) = match parse_arguments(arguments, edit) {
        Ok(parsed) => parsed,
        Err(error) => return Some(Err(error)),
    };
    workspace.open_without_approval(path, edit).map(|opened| opened.and_then(|file| operate(file, replacement)))
}

impl Tool for ReadTool {
    fn name(&self) -> &str { "read" }
    fn definition(&self) -> ToolDefinition { definition("read", "Read a UTF-8 text file.", false) }
    fn execute(&self, arguments: &Value) -> anyhow::Result<String> { execute(&self.workspace, arguments, false) }
    fn try_execute_without_approval(&self, arguments: &Value) -> Option<anyhow::Result<String>> {
        execute_without_approval(&self.workspace, arguments, false)
    }
}
impl Tool for EditTool {
    fn name(&self) -> &str { "edit" }
    fn definition(&self) -> ToolDefinition { definition("edit", "Replace exactly one occurrence in an existing UTF-8 text file.", true) }
    fn execute(&self, arguments: &Value) -> anyhow::Result<String> { execute(&self.workspace, arguments, true) }
    fn try_execute_without_approval(&self, arguments: &Value) -> Option<anyhow::Result<String>> {
        execute_without_approval(&self.workspace, arguments, true)
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::symlink;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct Fixture { root: PathBuf, workspace: PathBuf }
    impl Fixture {
        fn new() -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let root = std::env::temp_dir().join(format!("toy-agent-file-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
            let workspace = root.join("workspace");
            fs::create_dir_all(&workspace).unwrap();
            let root = fs::canonicalize(root).unwrap();
            let workspace = root.join("workspace");
            Self { root, workspace }
        }
    }
    impl Drop for Fixture { fn drop(&mut self) { let _ = fs::remove_dir_all(&self.root); } }

    #[test]
    fn reads_and_edits_relative_and_absolute_paths() {
        let f = Fixture::new();
        let path = f.workspace.join("file");
        fs::write(&path, "hello world").unwrap();
        let read = ReadTool::new(f.workspace.clone());
        let edit = EditTool::new(f.workspace.clone());
        assert_eq!(read.try_execute_without_approval(&json!({"path": "file"})).unwrap().unwrap(), "hello world");
        edit.try_execute_without_approval(&json!({"path": path, "old_text": "world", "new_text": "you"})).unwrap().unwrap();
        assert_eq!(read.try_execute_without_approval(&json!({"path": path})).unwrap().unwrap(), "hello you");
        edit.try_execute_without_approval(&json!({"path": "file", "old_text": "you", "new_text": "world"})).unwrap().unwrap();
        assert_eq!(fs::read_to_string(path).unwrap(), "hello world");
    }

    #[test]
    fn outside_paths_and_symlinks_require_approval() {
        let f = Fixture::new();
        let outside = f.root.join("outside");
        fs::write(&outside, "secret").unwrap();
        let similar = f.root.join("workspace-other");
        fs::create_dir(&similar).unwrap();
        fs::write(similar.join("file"), "other").unwrap();
        symlink(&outside, f.workspace.join("link")).unwrap();
        symlink("file", f.workspace.join("inner-link")).unwrap();
        fs::write(f.workspace.join("file"), "inside").unwrap();
        let read = ReadTool::new(f.workspace.clone());
        assert_eq!(read.try_execute_without_approval(&json!({"path": "inner-link"})).unwrap().unwrap(), "inside");
        let edit = EditTool::new(f.workspace.clone());
        for path in ["../outside".to_string(), outside.to_string_lossy().into_owned(), similar.join("file").to_string_lossy().into_owned(), "link".into()] {
            assert!(read.try_execute_without_approval(&json!({"path": path})).is_none());
            assert!(edit.try_execute_without_approval(&json!({"path": path, "old_text": "secret", "new_text": "changed"})).is_none());
        }
        assert_eq!(read.execute(&json!({"path": "../outside"})).unwrap(), "secret");
        edit.execute(&json!({"path": "link", "old_text": "secret", "new_text": "changed"})).unwrap();
        assert_eq!(fs::read_to_string(outside).unwrap(), "changed");
    }

    #[test]
    fn reports_missing_and_invalid_replacements_without_modifying_file() {
        let f = Fixture::new();
        let path = f.workspace.join("file");
        fs::write(&path, "same same").unwrap();
        let read = ReadTool::new(f.workspace.clone());
        let edit = EditTool::new(f.workspace.clone());
        assert!(read.try_execute_without_approval(&json!({"path": "missing"})).unwrap().is_err());
        assert!(edit.try_execute_without_approval(&json!({"path": "missing", "old_text": "x", "new_text": "y"})).unwrap().is_err());
        for old in ["", "same", "absent"] {
            assert!(edit.try_execute_without_approval(&json!({"path": "file", "old_text": old, "new_text": "x"})).unwrap().is_err());
        }
        assert_eq!(fs::read_to_string(path).unwrap(), "same same");
        fs::write(f.workspace.join("file"), "aaa").unwrap();
        assert!(edit.try_execute_without_approval(&json!({"path": "file", "old_text": "aa", "new_text": "x"})).unwrap().is_err());
        assert_eq!(fs::read_to_string(f.workspace.join("file")).unwrap(), "aaa");
    }

    #[test]
    fn pins_workspace_directory_when_its_path_is_replaced() {
        let f = Fixture::new();
        fs::write(f.workspace.join("file"), "inside").unwrap();
        let read = ReadTool::new(f.workspace.clone());
        let moved = f.root.join("moved");
        fs::rename(&f.workspace, &moved).unwrap();
        let outside = f.root.join("outside");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("file"), "outside").unwrap();
        symlink(&outside, &f.workspace).unwrap();
        assert_eq!(read.try_execute_without_approval(&json!({"path": "file"})).unwrap().unwrap(), "inside");
    }
}
