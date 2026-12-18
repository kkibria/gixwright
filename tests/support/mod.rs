//! Test support: isolated Git fixtures, independent observation and copies.

#![allow(dead_code)]

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

static COUNTER: AtomicUsize = AtomicUsize::new(0);

pub struct TempDir(pub PathBuf);

impl TempDir {
    pub fn new(label: &str) -> Self {
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let path =
            std::env::temp_dir().join(format!("gixwright-{label}-{}-{n}", std::process::id()));
        fs::create_dir_all(&path).expect("create temp dir");
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

impl std::ops::Deref for TempDir {
    type Target = Path;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

pub struct Fx {
    pub root: TempDir,
    pub git: PathBuf,
}

impl Fx {
    pub fn new(label: &str) -> Self {
        let root = TempDir::new(label);
        let git = std::env::var_os("GIXWRIGHT_TEST_GIT")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("git"));
        fs::create_dir_all(root.join("home")).expect("home");
        fs::write(root.join("home/.gitconfig"), b"").expect("global config");
        Self { root, git }
    }

    pub fn path(&self, rel: &str) -> PathBuf {
        self.root.join(rel)
    }

    fn command(&self, cwd: &Path) -> Command {
        let mut cmd = Command::new(&self.git);
        cmd.current_dir(cwd);
        cmd.env_clear();
        cmd.env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin");
        cmd.env("HOME", self.root.join("home"));
        cmd.env("XDG_CONFIG_HOME", self.root.join("home/.config"));
        cmd.env("TMPDIR", &self.root.0);
        cmd.env("LANG", "C");
        cmd.env("LC_ALL", "C");
        cmd.env("TZ", "UTC");
        cmd.env("GIT_CONFIG_NOSYSTEM", "1");
        cmd.env("GIT_CONFIG_GLOBAL", self.root.join("home/.gitconfig"));
        cmd.env("GIT_CEILING_DIRECTORIES", &self.root.0);
        cmd.env("GIT_AUTHOR_DATE", "2005-04-07T22:13:13 +0000");
        cmd.env("GIT_COMMITTER_DATE", "2005-04-07T22:13:13 +0000");
        cmd
    }

    pub fn run(&self, cwd: &Path, args: &[&str]) -> Output {
        self.command(cwd)
            .args(args)
            .output()
            .unwrap_or_else(|e| panic!("run {}: {e}", self.git.display()))
    }

    pub fn ok(&self, cwd: &Path, args: &[&str]) -> String {
        let out = self.run(cwd, args);
        assert!(
            out.status.success(),
            "git {:?} failed in {}: {}",
            args,
            cwd.display(),
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    pub fn probe(&self, cwd: &Path, args: &[&str]) -> (bool, String, String) {
        let out = self.run(cwd, args);
        (
            out.status.success(),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    }

    pub fn init(&self, repo: &Path, branch: &str) {
        fs::create_dir_all(repo).expect("repo dir");
        self.ok(repo, &["init", "-q", "-b", branch]);
        self.ok(repo, &["config", "user.name", "Gixwright Test"]);
        self.ok(repo, &["config", "user.email", "gixwright@example.com"]);
    }

    pub fn commit_file(&self, repo: &Path, rel: &str, content: &[u8], message: &str) -> String {
        let path = repo.join(rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("parent");
        }
        fs::write(&path, content).expect("write fixture file");
        self.ok(repo, &["add", "-A"]);
        self.ok(repo, &["commit", "-q", "-m", message]);
        self.ok(repo, &["rev-parse", "HEAD"]).trim().to_string()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiskEntry {
    File { mode: u32, content: Vec<u8> },
    Symlink(PathBuf),
    Dir,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Obs {
    pub head_name: Option<String>,
    pub head_id: Option<String>,
    pub refs: String,
    pub index: String,
    pub status: String,
    pub ignored: String,
    pub tree: BTreeMap<String, DiskEntry>,
}

pub fn observe(fx: &Fx, repo: &Path) -> Obs {
    let (name_ok, name, _) = fx.probe(repo, &["symbolic-ref", "-q", "--short", "HEAD"]);
    let (id_ok, id, _) = fx.probe(repo, &["rev-parse", "HEAD"]);
    Obs {
        head_name: name_ok.then(|| name.trim().to_string()),
        head_id: id_ok.then(|| id.trim().to_string()),
        refs: fx.ok(
            repo,
            &[
                "for-each-ref",
                "--format=%(refname) %(objectname)",
                "refs/heads",
            ],
        ),
        index: fx.ok(repo, &["ls-files", "--stage"]),
        status: fx.ok(
            repo,
            &["status", "--porcelain=v1", "--untracked-files=normal"],
        ),
        ignored: fx.ok(repo, &["status", "--porcelain=v1", "--ignored=matching"]),
        tree: snapshot(repo).expect("snapshot"),
    }
}

pub fn snapshot(root: &Path) -> std::io::Result<BTreeMap<String, DiskEntry>> {
    let mut out = BTreeMap::new();
    snapshot_inner(root, root, &mut out)?;
    Ok(out)
}

fn snapshot_inner(
    root: &Path,
    dir: &Path,
    out: &mut BTreeMap<String, DiskEntry>,
) -> std::io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let rel = path
            .strip_prefix(root)
            .expect("prefix")
            .to_string_lossy()
            .replace('\\', "/");
        if rel == ".git" {
            continue;
        }
        let meta = fs::symlink_metadata(&path)?;
        if meta.file_type().is_symlink() {
            out.insert(rel, DiskEntry::Symlink(fs::read_link(&path)?));
        } else if meta.is_dir() {
            out.insert(rel, DiskEntry::Dir);
            snapshot_inner(root, &path, out)?;
        } else {
            #[cfg(unix)]
            let mode = {
                use std::os::unix::fs::PermissionsExt;
                meta.permissions().mode() & 0o777
            };
            #[cfg(not(unix))]
            let mode = 0o644;
            out.insert(
                rel,
                DiskEntry::File {
                    mode,
                    content: fs::read(&path)?,
                },
            );
        }
    }
    Ok(())
}

pub fn copy_tree(src: &Path, dst: &Path) {
    if dst.exists() {
        fs::remove_dir_all(dst).expect("clear copy destination");
    }
    copy_entry(src, dst);
}

fn copy_entry(src: &Path, dst: &Path) {
    let meta = fs::symlink_metadata(src).expect("stat copy source");
    if meta.file_type().is_symlink() {
        #[cfg(unix)]
        {
            let target = fs::read_link(src).expect("readlink");
            if let Some(parent) = dst.parent() {
                fs::create_dir_all(parent).expect("mkdir");
            }
            std::os::unix::fs::symlink(target, dst).expect("symlink");
        }
        #[cfg(not(unix))]
        {
            panic!("symlink fixtures are unsupported on this platform");
        }
    } else if meta.is_dir() {
        fs::create_dir_all(dst).expect("mkdir copy");
        for entry in fs::read_dir(src).expect("readdir") {
            let entry = entry.expect("entry");
            copy_entry(&entry.path(), &dst.join(entry.file_name()));
        }
    } else {
        if let Some(parent) = dst.parent() {
            fs::create_dir_all(parent).expect("mkdir");
        }
        fs::copy(src, dst).expect("copy file");
        fs::set_permissions(dst, meta.permissions()).expect("chmod copy");
    }
}

pub fn open_repo(repo: &Path) -> gix::Repository {
    gix::open_opts(repo, gix::open::Options::isolated()).expect("open repo")
}

pub fn index_state(repo: &Path) -> gix::index::State {
    let repo = open_repo(repo);
    let file = gix::index::File::at(
        repo.index_path(),
        repo.object_hash(),
        false,
        Default::default(),
    )
    .expect("read index");
    file.into_parts().0
}

pub fn full_name(name: &str) -> gix::refs::FullName {
    name.try_into().expect("valid full name")
}
