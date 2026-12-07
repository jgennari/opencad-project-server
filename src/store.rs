use crate::error::Error;
use axum::http::StatusCode;
use fs2::FileExt;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsStr,
    fs::{self, File, OpenOptions},
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
};
use tempfile::TempDir;
use uuid::Uuid;

pub const FILE_LIMIT: usize = 32 * 1024 * 1024;
const PROJECT_LIMIT: usize = 1024;
const DOCUMENT_LIMIT: usize = 2048;
const HISTORY_PAGE: usize = 1000;
const HEAD: &str = "refs/heads/main";
const EMPTY_OID: &str = "0000000000000000000000000000000000000000";

#[derive(Clone)]
pub struct Store {
    root: PathBuf,
}
#[derive(Deserialize, Serialize)]
pub struct Project {
    pub id: String,
    pub name: String,
}
#[derive(Serialize)]
pub struct Document {
    path: String,
    version: String,
}
#[derive(Serialize)]
pub struct Revision {
    id: String,
    message: String,
    created: String,
}
pub enum Condition {
    Create,
    Match(String),
}

pub fn is_oid(value: &str) -> bool {
    value.len() == 40
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub fn validate_path(path: &str) -> Result<(), Error> {
    if path.is_empty()
        || path.len() > 512
        || path.contains('\\')
        || path.chars().any(char::is_control)
        || path.split('/').any(|part| {
            part.is_empty()
                || part == "."
                || part == ".."
                || part.len() > 255
                || part.eq_ignore_ascii_case(".git")
        })
    {
        return Err(Error::bad("invalid file path"));
    }
    Ok(())
}

fn path_marker(path: &str) -> String {
    use std::fmt::Write;
    let mut marker = String::with_capacity(15 + path.len() * 2);
    marker.push_str("Project-Path: [");
    for byte in path.bytes() {
        write!(marker, "{byte:02x}").expect("String writes cannot fail");
    }
    marker.push(']');
    marker
}

fn lock(path: &Path) -> Result<File, Error> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)?;
    FileExt::lock_exclusive(&file)?;
    Ok(file)
}

fn text(bytes: &[u8]) -> Result<&str, Error> {
    std::str::from_utf8(bytes).map_err(Error::internal)
}

fn project_id(id: &str) -> bool {
    id.len() == 32 && Uuid::parse_str(id).is_ok_and(|uuid| uuid.simple().to_string() == id)
}

impl Store {
    pub fn open(root: &Path) -> Result<Self, Error> {
        let mut dir = fs::DirBuilder::new();
        dir.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            dir.mode(0o700);
        }
        dir.create(root)?;
        let root = fs::canonicalize(root)?;
        let mut git = git_command();
        git.arg("--version");
        checked(git.output()?, "Git version check")?;
        Ok(Self { root })
    }

    pub fn projects(&self) -> Result<Vec<Project>, Error> {
        let mut projects = Vec::new();
        for entry in fs::read_dir(&self.root)? {
            let entry = entry?;
            let filename = entry.file_name();
            if let Some(id) = filename.to_str()
                && project_id(id)
                && entry.file_type()?.is_dir()
            {
                let project: Project =
                    serde_json::from_reader(File::open(entry.path().join("project.json"))?)
                        .map_err(Error::internal)?;
                if project.id != id {
                    return Err(Error::internal("project metadata ID mismatch"));
                }
                projects.push(project);
            }
        }
        projects.sort_by(|a, b| (&a.name, &a.id).cmp(&(&b.name, &b.id)));
        Ok(projects)
    }

    pub fn create_project(&self, name: String) -> Result<Project, Error> {
        let name = name.trim();
        if name.is_empty() || name.len() > 200 || name.chars().any(char::is_control) {
            return Err(Error::bad(
                "project name must be 1–200 UTF-8 bytes without control characters",
            ));
        }
        let _lock = lock(&self.root.join(".projects.lock"))?;
        if self.projects()?.len() >= PROJECT_LIMIT {
            return Err(Error::conflict("project limit reached"));
        }
        let project = Project {
            id: Uuid::new_v4().simple().to_string(),
            name: name.into(),
        };
        let tmp = TempDir::with_prefix_in(".init-", &self.root)?;
        checked(
            git_command()
                .args([
                    "init",
                    "--bare",
                    "--initial-branch=main",
                    "--object-format=sha1",
                    "--template=",
                ])
                .arg(tmp.path())
                .output()?,
            "initialize project",
        )?;
        let mut meta = File::create(tmp.path().join("project.json"))?;
        serde_json::to_writer(&mut meta, &project).map_err(Error::internal)?;
        meta.write_all(b"\n")?;
        // The repository may remain empty indefinitely. Persist its initial
        // config, HEAD and directory entries before publishing it.
        sync_tree(tmp.path())?;
        fs::rename(tmp.path(), self.root.join(&project.id))?;
        File::open(&self.root)?.sync_all()?;
        Ok(project)
    }

    pub fn repo(&self, id: &str) -> Result<Repo, Error> {
        let path = self.root.join(id);
        if !project_id(id) {
            return Err(Error::missing("project not found"));
        }
        match fs::symlink_metadata(&path) {
            Ok(meta) if meta.is_dir() => Ok(Repo { path }),
            Ok(_) => Err(Error::missing("project not found")),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                Err(Error::missing("project not found"))
            }
            Err(error) => Err(error.into()),
        }
    }
}

fn sync_tree(dir: &Path) -> Result<(), std::io::Error> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            sync_tree(&entry.path())?;
        } else {
            File::open(entry.path())?.sync_all()?;
        }
    }
    File::open(dir)?.sync_all()
}

pub struct Repo {
    path: PathBuf,
}

fn git_command() -> Command {
    let mut command = Command::new("git");
    command
        .env_clear()
        .env(
            "PATH",
            std::env::var_os("PATH").unwrap_or_else(|| "/usr/bin:/bin".into()),
        )
        .env("LC_ALL", "C")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_AUTHOR_NAME", "Project Server")
        .env("GIT_AUTHOR_EMAIL", "project-server@localhost")
        .env("GIT_COMMITTER_NAME", "Project Server")
        .env("GIT_COMMITTER_EMAIL", "project-server@localhost")
        .args([
            "--no-replace-objects",
            "-c",
            "core.fsync=all",
            "-c",
            "gc.auto=0",
            "-c",
            "core.hooksPath=/dev/null",
        ]);
    command
}

fn checked(output: Output, task: &str) -> Result<Vec<u8>, Error> {
    if output.status.success() {
        Ok(output.stdout)
    } else {
        Err(Error::internal(format_args!(
            "Git {task} failed ({}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        )))
    }
}

impl Repo {
    fn cmd(&self) -> Command {
        let mut command = git_command();
        command.arg("--git-dir").arg(&self.path);
        command
    }

    fn git(&self, args: &[&str]) -> Result<Vec<u8>, Error> {
        checked(self.cmd().args(args).output()?, args[0])
    }

    fn head(&self) -> Result<Option<String>, Error> {
        let output = self
            .cmd()
            .args(["rev-parse", "--verify", "--quiet", HEAD])
            .output()?;
        if output.status.code() == Some(1) && output.stderr.is_empty() {
            return Ok(None);
        }
        let bytes = checked(output, "read HEAD")?;
        Ok(Some(oid(&bytes)?))
    }

    fn files(&self, head: &str) -> Result<BTreeMap<String, String>, Error> {
        let output = self.git(&["ls-tree", "-rz", "--full-tree", head])?;
        let mut files = BTreeMap::new();
        for entry in output.split(|b| *b == 0).filter(|entry| !entry.is_empty()) {
            let (info, path) = text(entry)?
                .split_once('\t')
                .ok_or_else(|| Error::internal("invalid tree entry"))?;
            let id = info
                .strip_prefix("100644 blob ")
                .filter(|id| is_oid(id))
                .ok_or_else(|| Error::internal("project tree contains a non-regular file"))?;
            files.insert(path.into(), id.into());
        }
        Ok(files)
    }

    pub fn documents(&self) -> Result<Vec<Document>, Error> {
        let Some(head) = self.head()? else {
            return Ok(vec![]);
        };
        let paths = self.files(&head)?;
        let mut pending: BTreeMap<String, String> = paths
            .into_keys()
            .map(|path| (path_marker(&path), path))
            .collect();
        if pending.is_empty() {
            return Ok(vec![]);
        }
        let mut documents = Vec::with_capacity(pending.len());
        self.walk_changes(&head, None, |revision, marker| {
            if let Some(path) = pending.remove(marker) {
                documents.push(Document {
                    path,
                    version: revision.id,
                });
            }
            pending.is_empty()
        })?;
        if !pending.is_empty() {
            return Err(Error::internal("missing file versions in Git history"));
        }
        documents.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(documents)
    }

    // Grep accelerates a per-file search, but it searches subjects too.
    // Always match against the body field, which clients cannot set.
    fn walk_changes(
        &self,
        head: &str,
        marker_filter: Option<&str>,
        mut stop: impl FnMut(Revision, &str) -> bool,
    ) -> Result<(), Error> {
        let mut command = self.cmd();
        command.args(["log", "--first-parent", "--format=%H%x09%aI%x09%s%x09%b"]);
        if let Some(marker) = marker_filter {
            command
                .arg("--fixed-strings")
                .arg(format!("--grep={marker}"));
        }
        let mut child = command.arg(head).stdout(Stdio::piped()).spawn()?;
        let stdout = child.stdout.take().expect("piped stdout");
        let result = (|| -> Result<bool, Error> {
            for line in BufReader::new(stdout).lines() {
                let line = line?;
                if line.is_empty() {
                    continue;
                }
                let mut fields = line.splitn(4, '\t');
                let mut field = || {
                    fields
                        .next()
                        .ok_or_else(|| Error::internal("invalid revision in Git log"))
                };
                let id = field()?;
                let created = field()?;
                let message = field()?;
                let marker = field()?;
                if !is_oid(id) || !marker.starts_with("Project-Path: [") {
                    return Err(Error::internal("invalid project metadata in Git log"));
                }
                if marker_filter.is_none_or(|filter| filter == marker)
                    && stop(
                        Revision {
                            id: id.into(),
                            created: created.into(),
                            message: message.into(),
                        },
                        marker,
                    )
                {
                    return Ok(true);
                }
            }
            Ok(false)
        })();
        if !matches!(result, Ok(false)) {
            let _ = child.kill();
        }
        let status = child.wait()?;
        if !result? && !status.success() {
            return Err(Error::internal(format_args!("Git log failed ({status})")));
        }
        Ok(())
    }

    fn latest(&self, head: &str, path: &str) -> Result<Option<String>, Error> {
        let mut latest = None;
        self.walk_changes(head, Some(&path_marker(path)), |revision, _| {
            latest = Some(revision.id);
            true
        })?;
        Ok(latest)
    }

    fn check_revision(&self, head: &str, path: &str, revision: &str) -> Result<(), Error> {
        if !is_oid(revision) {
            return Err(Error::bad("invalid revision"));
        }
        let rev_range = format!("{revision}^!");
        // Only serve commits in the live branch's history. A locally present
        // but never published object is not a revision.
        let rev = self
            .cmd()
            .args(["merge-base", "--is-ancestor", revision, head])
            .output()?;
        if rev.status.code() == Some(1) || rev.status.code() == Some(128) {
            return Err(Error::missing("revision not found"));
        }
        checked(rev, "verify revision ancestry")?;
        let candidate = self.latest(&rev_range, path)?;
        if candidate.as_deref() != Some(revision) {
            return Err(Error::missing("revision not found for this file"));
        }
        Ok(())
    }

    pub fn read_file(
        &self,
        path: &str,
        revision: Option<&str>,
    ) -> Result<(Vec<u8>, String), Error> {
        validate_path(path)?;
        let head = self
            .head()?
            .ok_or_else(|| Error::missing("file not found"))?;
        let version = match revision {
            Some(revision) => {
                self.check_revision(&head, path, revision)?;
                revision.into()
            }
            None => self
                .latest(&head, path)?
                .ok_or_else(|| Error::missing("file not found"))?,
        };
        let bytes = self.git(&["cat-file", "blob", &format!("{version}:{path}")])?;
        Ok((bytes, version))
    }

    pub fn history(&self, path: &str, before: Option<&str>) -> Result<Vec<Revision>, Error> {
        validate_path(path)?;
        let head = self
            .head()?
            .ok_or_else(|| Error::missing("file not found"))?;
        let start = match before {
            Some(before) => {
                self.check_revision(&head, path, before)?;
                let output = self
                    .cmd()
                    .args(["rev-parse", "--verify", "--quiet", &format!("{before}^")])
                    .output()?;
                if output.status.code() == Some(1) {
                    return Ok(vec![]);
                }
                oid(&checked(output, "read revision parent")?)?
            }
            None => {
                if self.latest(&head, path)?.is_none() {
                    return Err(Error::missing("file not found"));
                }
                head
            }
        };
        let mut revisions = Vec::new();
        self.walk_changes(&start, Some(&path_marker(path)), |revision, _| {
            revisions.push(revision);
            revisions.len() >= HISTORY_PAGE
        })?;
        Ok(revisions)
    }

    pub fn write_file(
        &self,
        path: &str,
        condition: Condition,
        contents: Option<&[u8]>,
        revision: Option<&str>,
        message: Option<&str>,
    ) -> Result<String, Error> {
        validate_path(path)?;
        if message.is_some_and(|value| {
            value.len() > 200
                || value.trim().is_empty()
                || value
                    .chars()
                    .any(|ch| ch.is_control() || matches!(ch, '\u{2028}' | '\u{2029}'))
        }) {
            return Err(Error::bad(
                "revision message must be one line of 1–200 UTF-8 bytes without control characters",
            ));
        }
        let message = message.map(str::trim);
        let _lock = lock(&self.path.join("project-write.lock"))?;
        let head = self.head()?;
        let files = head
            .as_deref()
            .map(|head| self.files(head))
            .transpose()?
            .unwrap_or_default();
        let exists = files.contains_key(path);
        match condition {
            Condition::Create if exists => return Err(Error::stale()),
            Condition::Match(expected) => {
                let current = match head.as_deref().filter(|_| exists) {
                    Some(head) => self.latest(head, path)?,
                    None => None,
                };
                if current.as_deref() != Some(expected.as_str()) {
                    return Err(Error::stale());
                }
            }
            Condition::Create => {}
        }
        if !exists {
            if files.len() >= DOCUMENT_LIMIT {
                return Err(Error::conflict("document limit reached"));
            }
            if files.keys().any(|other| {
                other
                    .strip_prefix(path)
                    .is_some_and(|suffix| suffix.starts_with('/'))
                    || path
                        .strip_prefix(other)
                        .is_some_and(|suffix| suffix.starts_with('/'))
            }) {
                return Err(Error::conflict(
                    "file path conflicts with an existing file or directory",
                ));
            }
        }

        let (blob, default_message) = if let Some(revision) = revision {
            let head = head
                .as_deref()
                .ok_or_else(|| Error::missing("revision not found"))?;
            self.check_revision(head, path, revision)?;
            let object = self.git(&["rev-parse", "--verify", &format!("{revision}:{path}")])?;
            (oid(&object)?, "Restore file")
        } else {
            let bytes = contents.ok_or_else(|| Error::internal("no file data provided"))?;
            if bytes.len() > FILE_LIMIT {
                return Err(Error::new(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    "file exceeds size limit",
                ));
            }
            let blob = self.hash(bytes)?;
            (blob, if exists { "Save file" } else { "Create file" })
        };

        let temp = TempDir::with_prefix_in(".index-", &self.path)?;
        let index = temp.path().join("index");
        let mut read = self.cmd();
        read.env("GIT_INDEX_FILE", &index)
            .arg("read-tree")
            .arg(head.as_deref().unwrap_or("--empty"));
        checked(read.output()?, "read index")?;
        self.index_git(
            index.as_os_str(),
            &[
                "update-index",
                "--add",
                "--cacheinfo",
                "100644",
                &blob,
                path,
            ],
        )?;
        let tree = oid(&self.index_git(index.as_os_str(), &["write-tree"])?)?;
        let mut args = vec!["commit-tree", &tree];
        if let Some(parent) = &head {
            args.extend(["-p", parent]);
        }
        let marker = path_marker(path);
        args.extend(["-m", message.unwrap_or(default_message), "-m", &marker]);
        let commit = oid(&self.git(&args)?)?;
        self.sync_objects(&tree, &commit, &blob, path)?;
        let expected = head.as_deref().unwrap_or(EMPTY_OID);
        self.git(&["update-ref", HEAD, &commit, expected])?;
        // Explicitly sync the ref directory entries as well as Git's
        // configured fsync of objects and the reference itself.
        File::open(self.path.join("refs/heads"))?.sync_all()?;
        File::open(self.path.join("refs"))?.sync_all()?;
        Ok(commit)
    }

    fn sync_objects(&self, tree: &str, commit: &str, blob: &str, path: &str) -> Result<(), Error> {
        // Git syncs object contents before linking them into the object
        // store. Persist the loose-object directory entries before publishing
        // a reference that depends on them.
        let mut fanout = BTreeSet::from([
            tree[..2].to_owned(),
            commit[..2].to_owned(),
            blob[..2].to_owned(),
        ]);
        let ancestors: Vec<String> = path
            .match_indices('/')
            .map(|(i, _)| format!("{tree}:{}", &path[..i]))
            .collect();
        if !ancestors.is_empty() {
            let mut args = vec!["rev-parse"];
            args.extend(ancestors.iter().map(String::as_str));
            let objects = self.git(&args)?;
            for id in text(&objects)?.lines() {
                if !is_oid(id) {
                    return Err(Error::internal("expected a Git subtree ID"));
                }
                fanout.insert(id[..2].into());
            }
        }
        let objects = self.path.join("objects");
        for dir in fanout {
            match File::open(objects.join(dir)) {
                Ok(dir) => dir.sync_all()?,
                // A previously stored object may have since been packed.
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                Err(err) => return Err(err.into()),
            }
        }
        File::open(objects)?.sync_all()?;
        Ok(())
    }

    fn index_git(&self, index: &OsStr, args: &[&str]) -> Result<Vec<u8>, Error> {
        checked(
            self.cmd()
                .env("GIT_INDEX_FILE", index)
                .args(args)
                .output()?,
            args[0],
        )
    }

    fn hash(&self, bytes: &[u8]) -> Result<String, Error> {
        let mut child = self
            .cmd()
            .args(["hash-object", "-w", "--stdin"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let write = child.stdin.take().expect("piped stdin").write_all(bytes);
        let output = child.wait_with_output()?;
        let output = checked(output, "write blob")?;
        write?;
        oid(&output)
    }
}

fn oid(bytes: &[u8]) -> Result<String, Error> {
    let value = text(bytes)?.trim();
    if !is_oid(value) {
        return Err(Error::internal("expected a Git object ID"));
    }
    Ok(value.into())
}
