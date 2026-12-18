//! Internal transition planning: compare previous index, worktree and target
//! index, then produce a safe, revalidated plan. Planning never mutates.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Component, Path, PathBuf};

use gix::bstr::{BStr, BString, ByteSlice, ByteVec};
use gix::index::entry::{Mode, Stage, Stat};
use gix::refs::FullName;

use crate::error::{Refusal, Result, TransitionError, Unsupported};
use crate::options::{CollisionPolicy, TransitionOptions};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DiskKind {
    File { executable: bool },
    Symlink,
    Dir,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct DiskFingerprint {
    pub kind: DiskKind,
    /// Content hash of a file or symlink target; `None` for directories.
    pub content: Option<gix::ObjectId>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct IndexEntryData {
    pub mode: Mode,
    pub id: gix::ObjectId,
    pub stage: Stage,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PlannedAction {
    Create,
    Update,
    Remove,
}

#[derive(Debug, Clone)]
pub(crate) struct PlannedEntry {
    pub path: BString,
    /// Repository-relative path converted once, so application has no
    /// fallible path conversion after mutation begins.
    pub native_path: PathBuf,
    pub action: PlannedAction,
    pub target: Option<IndexEntryData>,
    pub expected_disk: Option<DiskFingerprint>,
}

#[derive(Debug)]
pub(crate) struct TransitionPlan {
    pub target_state: gix::index::State,
    pub switch_to: Option<FullName>,
    pub head_before: Option<FullName>,
    pub head_id_before: Option<gix::ObjectId>,
    pub base_checksum: Option<gix::ObjectId>,
    pub target_id: Option<gix::ObjectId>,
    pub entries: Vec<PlannedEntry>,
    pub preserved: Vec<BString>,
}

pub(crate) struct PlanRequest<'a> {
    pub repo: &'a gix::Repository,
    pub target_state: gix::index::State,
    pub switch_to: Option<FullName>,
    pub target_id: Option<gix::ObjectId>,
    pub options: TransitionOptions,
}

fn bstring(path: &Path) -> Result<BString> {
    let bytes = gix::path::into_bstr(path).map_err(|e| TransitionError::gix("convert path", e))?;
    // Index paths always use '/' separators; on Windows the native path uses
    // '\', which would otherwise make worktree keys unmatchable.
    Ok(gix::path::to_unix_separators_on_windows(bytes).into_owned())
}

pub(crate) fn index_map(state: &gix::index::State) -> BTreeMap<BString, IndexEntryData> {
    let mut map = BTreeMap::new();
    for entry in state.entries() {
        map.insert(
            entry.path(state).to_owned(),
            IndexEntryData {
                mode: entry.mode,
                id: entry.id,
                stage: entry.stage(),
            },
        );
    }
    map
}

fn admit(
    repo: &gix::Repository,
    base: &gix::index::State,
    target: &gix::index::State,
) -> Result<()> {
    if repo.workdir().is_none() {
        return Err(TransitionError::Unsupported(Unsupported::BareRepository));
    }
    match repo.kind() {
        gix::repository::Kind::Common => {}
        gix::repository::Kind::LinkedWorkTree => {
            return Err(TransitionError::Unsupported(Unsupported::LinkedWorktree));
        }
        gix::repository::Kind::Submodule => {
            return Err(TransitionError::Unsupported(
                Unsupported::SubmoduleRepository,
            ));
        }
    }
    if base.is_sparse() {
        return Err(TransitionError::Unsupported(Unsupported::SparseIndex));
    }
    if base.link().is_some() || shared_index_present(repo) {
        return Err(TransitionError::Unsupported(Unsupported::SplitIndex));
    }
    for entry in base.entries() {
        validate_index_path(entry.path(base))?;
        if entry.stage() != Stage::Unconflicted {
            return Err(TransitionError::Unsupported(Unsupported::UnmergedBaseIndex));
        }
        if entry.mode == Mode::COMMIT {
            return Err(TransitionError::Unsupported(Unsupported::SubmoduleEntry(
                entry.path(base).to_owned(),
            )));
        }
    }
    for entry in target.entries() {
        validate_index_path(entry.path(target))?;
        if entry.stage() != Stage::Unconflicted {
            return Err(TransitionError::Refused(Refusal::ConflictedTargetIndex));
        }
        if entry.mode == Mode::COMMIT {
            return Err(TransitionError::Unsupported(Unsupported::SubmoduleEntry(
                entry.path(target).to_owned(),
            )));
        }
    }
    // Attribute changes would require a target-index-driven filter stack; the
    // checkout primitive derives attributes from the current index. Refuse
    // rather than silently apply the wrong conversion.
    let base_attrs = attribute_entries(base);
    let target_attrs = attribute_entries(target);
    for (path, target_id) in target_attrs {
        if base_attrs.get(&path).copied() != Some(target_id) {
            return Err(TransitionError::Unsupported(
                Unsupported::AttributesChanged(path),
            ));
        }
    }
    Ok(())
}

fn shared_index_present(repo: &gix::Repository) -> bool {
    let index_path = repo.index_path();
    let Some(parent) = index_path.parent() else {
        return false;
    };
    match fs::read_dir(parent) {
        Ok(entries) => entries.flatten().any(|entry| {
            entry
                .file_name()
                .to_str()
                .is_some_and(|name| name.starts_with("sharedindex."))
        }),
        Err(_) => false,
    }
}

fn validate_index_path(path: &BStr) -> Result<()> {
    let native = gix::path::from_bstr(path)?;
    let mut components = native.components();
    if native.is_absolute() || components.next().is_none() {
        return Err(TransitionError::Refused(Refusal::UnsafePath(
            path.to_owned(),
        )));
    }
    for component in native.components() {
        if !matches!(component, Component::Normal(_)) {
            return Err(TransitionError::Refused(Refusal::UnsafePath(
                path.to_owned(),
            )));
        }
    }
    Ok(())
}

fn attribute_entries(state: &gix::index::State) -> BTreeMap<BString, gix::ObjectId> {
    let mut out = BTreeMap::new();
    for entry in state.entries() {
        let path = entry.path(state);
        if path == b".gitattributes".as_bstr() || path.ends_with(b"/.gitattributes") {
            out.insert(path.to_owned(), entry.id);
        }
    }
    out
}

fn scan_worktree(workdir: &Path) -> Result<BTreeMap<BString, DiskKind>> {
    let mut out = BTreeMap::new();
    scan_dir(workdir, workdir, &mut out)?;
    Ok(out)
}

fn scan_dir(root: &Path, dir: &Path, out: &mut BTreeMap<BString, DiskKind>) -> Result<()> {
    let mut entries = Vec::new();
    for entry in fs::read_dir(dir).map_err(|e| TransitionError::io(dir, e))? {
        entries.push(entry.map_err(|e| TransitionError::io(dir, e))?);
    }
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let path = entry.path();
        let rel = path
            .strip_prefix(root)
            .map_err(|e| TransitionError::Gix(format!("strip worktree prefix: {e}")))?;
        if rel == Path::new(".git") {
            continue;
        }
        let key = bstring(rel)?;
        let meta = fs::symlink_metadata(&path).map_err(|e| TransitionError::io(&path, e))?;
        if meta.is_dir() {
            out.insert(key, DiskKind::Dir);
            scan_dir(root, &path, out)?;
        } else if meta.file_type().is_symlink() {
            out.insert(key, DiskKind::Symlink);
        } else {
            out.insert(
                key,
                DiskKind::File {
                    executable: is_executable(&meta),
                },
            );
        }
    }
    Ok(())
}

#[cfg(unix)]
fn is_executable(meta: &fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    meta.permissions().mode() & 0o111 != 0
}

#[cfg(not(unix))]
fn is_executable(_meta: &fs::Metadata) -> bool {
    false
}

fn is_ignored(repo: &gix::Repository, index: &gix::index::State, path: &BStr) -> Result<bool> {
    let mut stack = repo
        .excludes(
            index,
            None,
            gix::worktree::stack::state::ignore::Source::WorktreeThenIdMappingIfNotSkipped,
        )
        .map_err(|e| TransitionError::gix("excludes", e))?;
    let is_dir = match repo.workdir() {
        Some(workdir) => workdir.join(gix::path::from_bstr(path)?.as_ref()).is_dir(),
        None => false,
    };
    let mode = is_dir.then_some(Mode::DIR);
    let platform = stack
        .at_path(gix::path::from_bstr(path)?.as_ref(), mode)
        .map_err(|e| TransitionError::gix("ignore lookup", e))?;
    Ok(platform.is_excluded())
}

pub(crate) fn disk_fingerprint(path: &Path, kind: DiskKind) -> Result<DiskFingerprint> {
    let content = match kind {
        DiskKind::Dir => Some(dir_content_hash(path)?),
        DiskKind::Symlink => {
            let target = fs::read_link(path).map_err(|e| TransitionError::io(path, e))?;
            Some(hash_bytes(target.to_string_lossy().as_bytes()))
        }
        DiskKind::File { .. } => {
            let data = fs::read(path).map_err(|e| TransitionError::io(path, e))?;
            Some(hash_bytes(&data))
        }
    };
    Ok(DiskFingerprint { kind, content })
}

fn dir_content_hash(dir: &Path) -> Result<gix::ObjectId> {
    let mut buf = Vec::new();
    collect_dir(dir, dir, &mut buf)?;
    Ok(hash_bytes(&buf))
}

fn collect_dir(root: &Path, dir: &Path, buf: &mut Vec<u8>) -> Result<()> {
    let mut entries = Vec::new();
    for entry in fs::read_dir(dir).map_err(|e| TransitionError::io(dir, e))? {
        entries.push(entry.map_err(|e| TransitionError::io(dir, e))?);
    }
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let path = entry.path();
        let rel = path
            .strip_prefix(root)
            .map_err(|e| TransitionError::Gix(format!("strip dir prefix: {e}")))?;
        let rel = bstring(rel)?;
        let meta = fs::symlink_metadata(&path).map_err(|e| TransitionError::io(&path, e))?;
        if meta.is_dir() {
            buf.push(b'd');
            buf.extend_from_slice(&rel);
            buf.push(0);
            collect_dir(root, &path, buf)?;
        } else if meta.file_type().is_symlink() {
            let target = fs::read_link(&path).map_err(|e| TransitionError::io(&path, e))?;
            buf.push(b'l');
            buf.extend_from_slice(&rel);
            buf.push(0);
            buf.extend_from_slice(target.to_string_lossy().as_bytes());
            buf.push(0);
        } else {
            let data = fs::read(&path).map_err(|e| TransitionError::io(&path, e))?;
            let id = hash_bytes(&data);
            buf.push(b'f');
            buf.extend_from_slice(&rel);
            buf.push(0);
            buf.extend_from_slice(id.as_bytes());
        }
    }
    Ok(())
}

fn hash_bytes(data: &[u8]) -> gix::ObjectId {
    // SHA-1 content fingerprint; repository object hashing is not needed here.
    gix::objs::compute_hash(gix::hash::Kind::Sha1, gix::objs::Kind::Blob, data)
        .expect("sha1 is a valid hash kind")
}

pub(crate) fn check_symlink_escape(workdir: &Path, path: &BStr) -> Result<()> {
    let rel = gix::path::from_bstr(path)?;
    let mut cursor = workdir.to_path_buf();
    let components: Vec<Component<'_>> = rel.components().collect();
    for component in components.iter().take(components.len().saturating_sub(1)) {
        cursor.push(component.as_os_str());
        match fs::symlink_metadata(&cursor) {
            Ok(meta) if meta.file_type().is_symlink() => {
                let resolved =
                    fs::canonicalize(&cursor).map_err(|e| TransitionError::io(&cursor, e))?;
                let root =
                    fs::canonicalize(workdir).map_err(|e| TransitionError::io(workdir, e))?;
                if !resolved.starts_with(&root) {
                    return Err(TransitionError::Refused(Refusal::SymlinkEscape(
                        path.to_owned(),
                    )));
                }
            }
            _ => {}
        }
    }
    Ok(())
}

fn case_aliases(
    workdir: &Path,
    targets: &BTreeSet<BString>,
    base: &BTreeMap<BString, IndexEntryData>,
    removals: &BTreeSet<BString>,
) -> Result<Vec<BString>> {
    let mut aliases = BTreeSet::new();
    for target in targets {
        let rel = gix::path::from_bstr(target)?;
        let components: Vec<Component<'_>> = rel.components().collect();
        let mut prefix = PathBuf::new();
        for component in &components {
            let want = component.as_os_str().to_string_lossy().to_string();
            let dir = workdir.join(&prefix);
            let parent_key = bstring(&prefix)?;
            if dir.is_dir() {
                for entry in fs::read_dir(&dir).map_err(|e| TransitionError::io(&dir, e))? {
                    let entry = entry.map_err(|e| TransitionError::io(&dir, e))?;
                    let name = entry.file_name().to_string_lossy().to_string();
                    if name != want && name.eq_ignore_ascii_case(&want) {
                        let alias_rel = if parent_key.is_empty() {
                            BString::from(name.as_str())
                        } else {
                            let mut joined = parent_key.clone();
                            joined.push(b'/');
                            joined.push_str(name.as_str());
                            joined
                        };
                        if !removals.contains(&alias_rel) && !base.contains_key(&alias_rel) {
                            aliases.insert(alias_rel);
                        }
                    }
                }
            }
            prefix.push(component.as_os_str());
        }
    }
    Ok(aliases.into_iter().collect())
}

fn dir_blockers(
    dir_path: &BStr,
    disk: &BTreeMap<BString, DiskKind>,
    removals: &BTreeSet<BString>,
) -> Vec<BString> {
    let mut prefix = dir_path.to_owned();
    prefix.push(b'/');
    disk.keys()
        .filter(|p| p.starts_with(&prefix) && !removals.contains(*p))
        .cloned()
        .collect()
}

fn ancestor_blockers(
    target: &BStr,
    disk: &BTreeMap<BString, DiskKind>,
    removals: &BTreeSet<BString>,
) -> Vec<BString> {
    let mut blockers = Vec::new();
    let mut cursor = target.to_owned();
    while let Some(pos) = cursor.rfind_byte(b'/') {
        cursor.truncate(pos);
        if let Some(kind) = disk.get(&cursor)
            && matches!(kind, DiskKind::File { .. } | DiskKind::Symlink)
            && !removals.contains(&cursor)
        {
            blockers.push(cursor.clone());
        }
    }
    blockers
}

fn preserved_paths(
    disk: &BTreeMap<BString, DiskKind>,
    base: &BTreeMap<BString, IndexEntryData>,
    target: &BTreeMap<BString, IndexEntryData>,
) -> Vec<BString> {
    let mut kept: Vec<BString> = Vec::new();
    for path in disk.keys() {
        if base.contains_key(path) || target.contains_key(path) {
            continue;
        }
        let under_kept = kept.iter().any(|parent| {
            path == parent || (path.starts_with(parent) && path.get(parent.len()) == Some(&b'/'))
        });
        if !under_kept {
            kept.push(path.clone());
        }
    }
    kept
}

fn head_branch(repo: &gix::Repository) -> Result<(Option<FullName>, Option<gix::ObjectId>)> {
    let head = repo.head().map_err(|e| TransitionError::gix("head", e))?;
    Ok((
        head.referent_name().map(ToOwned::to_owned),
        head.id().map(|id| id.detach()),
    ))
}

pub(crate) fn plan(request: PlanRequest<'_>) -> Result<TransitionPlan> {
    let repo = request.repo;
    let workdir = repo
        .workdir()
        .ok_or(TransitionError::Unsupported(Unsupported::BareRepository))?
        .to_path_buf();
    let index = repo.index().map_err(|e| TransitionError::gix("index", e))?;
    let base_state: &gix::index::State = &index;
    admit(repo, base_state, &request.target_state)?;

    let (head_before, head_id_before) = head_branch(repo)?;
    if request.switch_to.is_some() && (head_before.is_none() || head_id_before.is_none()) {
        return Err(TransitionError::Refused(Refusal::HeadNotOnBranch));
    }

    let base = index_map(base_state);
    let target = index_map(&request.target_state);
    let disk = scan_worktree(&workdir)?;

    if repo
        .is_dirty()
        .map_err(|e| TransitionError::gix("dirty check", e))?
    {
        return Err(TransitionError::Refused(Refusal::DirtyTrackedState));
    }

    let mut removals: BTreeSet<BString> = BTreeSet::new();
    for path in base.keys() {
        if !target.contains_key(path) && disk.contains_key(path) {
            removals.insert(path.clone());
        }
    }

    let mut entries = Vec::new();
    let mut untracked = Vec::new();
    let mut ignored = Vec::new();
    let mut blockers = Vec::new();

    for (path, target_entry) in &target {
        let disk_kind = disk.get(path).copied();
        let base_entry = base.get(path).copied();
        let needs_update = match base_entry {
            Some(base_entry) => {
                base_entry.id != target_entry.id || base_entry.mode != target_entry.mode
            }
            None => true,
        };
        if !needs_update && disk_kind.is_some() {
            continue;
        }
        match disk_kind {
            None => {
                let ancestors = ancestor_blockers(path.as_bstr(), &disk, &removals);
                if !ancestors.is_empty() {
                    blockers.extend(ancestors);
                    continue;
                }
                entries.push(PlannedEntry {
                    path: path.clone(),
                    native_path: workdir.join(gix::path::from_bstr(path)?),
                    action: PlannedAction::Create,
                    target: Some(*target_entry),
                    expected_disk: None,
                });
            }
            Some(DiskKind::Dir) => {
                let leftover = dir_blockers(path.as_bstr(), &disk, &removals);
                if !leftover.is_empty() {
                    blockers.extend(leftover);
                    continue;
                }
                entries.push(PlannedEntry {
                    path: path.clone(),
                    native_path: workdir.join(gix::path::from_bstr(path)?),
                    action: PlannedAction::Create,
                    target: Some(*target_entry),
                    expected_disk: Some(disk_fingerprint(
                        &workdir.join(gix::path::from_bstr(path)?),
                        DiskKind::Dir,
                    )?),
                });
            }
            Some(kind) => {
                let action = if base_entry.is_some() {
                    PlannedAction::Update
                } else {
                    let is_ignored = is_ignored(repo, base_state, path.as_bstr())?;
                    if is_ignored {
                        if request.options.collisions == CollisionPolicy::OverwriteIgnored {
                            PlannedAction::Update
                        } else {
                            ignored.push(path.clone());
                            continue;
                        }
                    } else {
                        untracked.push(path.clone());
                        continue;
                    }
                };
                entries.push(PlannedEntry {
                    path: path.clone(),
                    native_path: workdir.join(gix::path::from_bstr(path)?),
                    action,
                    target: Some(*target_entry),
                    expected_disk: Some(disk_fingerprint(
                        &workdir.join(gix::path::from_bstr(path)?),
                        kind,
                    )?),
                });
            }
        }
    }

    for path in &removals {
        let kind = disk[path];
        entries.push(PlannedEntry {
            path: path.clone(),
            native_path: workdir.join(gix::path::from_bstr(path)?),
            action: PlannedAction::Remove,
            target: None,
            expected_disk: Some(disk_fingerprint(
                &workdir.join(gix::path::from_bstr(path)?),
                kind,
            )?),
        });
    }
    entries.sort_by(|a, b| a.path.cmp(&b.path));

    if !untracked.is_empty() {
        return Err(TransitionError::Refused(Refusal::UntrackedCollision(
            untracked,
        )));
    }
    if !ignored.is_empty() {
        return Err(TransitionError::Refused(Refusal::IgnoredCollision(ignored)));
    }
    if !blockers.is_empty() {
        return Err(TransitionError::Refused(Refusal::UntrackedCollision(
            blockers,
        )));
    }

    let targets: BTreeSet<BString> = entries
        .iter()
        .filter(|e| e.action != PlannedAction::Remove)
        .map(|e| e.path.clone())
        .collect();
    let aliases = case_aliases(&workdir, &targets, &base, &removals)?;
    if !aliases.is_empty() {
        return Err(TransitionError::Refused(Refusal::CaseAlias(aliases)));
    }
    for entry in &entries {
        check_symlink_escape(&workdir, entry.path.as_bstr())?;
    }

    Ok(TransitionPlan {
        target_state: request.target_state,
        switch_to: request.switch_to,
        head_before,
        head_id_before,
        base_checksum: index.checksum(),
        target_id: request.target_id,
        entries,
        preserved: preserved_paths(&disk, &base, &target),
    })
}

/// Refresh stat data for every target entry from disk. Used after worktree writes.
pub(crate) fn refresh_stats(workdir: &Path, state: &mut gix::index::State) -> Result<()> {
    let mut updates = Vec::new();
    for entry in state.entries() {
        let path = entry.path(state).to_owned();
        let abs = workdir.join(gix::path::from_bstr(&path)?);
        let meta = gix::index::fs::Metadata::from_path_no_follow(&abs)
            .map_err(|e| TransitionError::io(&abs, e))?;
        let stat = Stat::from_fs(&meta)
            .map_err(|e| TransitionError::Gix(format!("stat conversion: {e}")))?;
        updates.push((path, stat));
    }
    for (path, stat) in updates {
        if let Some(idx) = state.entry_index_by_path_and_stage(path.as_bstr(), Stage::Unconflicted)
        {
            state.entries_mut()[idx].stat = stat;
        }
    }
    Ok(())
}
