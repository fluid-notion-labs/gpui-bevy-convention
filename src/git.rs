//! Git history via libgit2: commit list plus per-commit diffs for the
//! canvas cards. Diffs are computed lazily and cached; line counts are
//! gathered for the whole commit even where display is truncated.

use std::collections::HashMap;
use std::path::Path;

use git2::{Delta, Oid, Repository};

/// Show at most this many diff lines per file.
const MAX_LINES_PER_FILE: usize = 120;
/// Stop adding files after this many diff lines in total.
const MAX_TOTAL_LINES: usize = 500;
/// Show at most this many files per diff; the rest are counted only.
const MAX_FILES: usize = 10;

#[derive(Clone)]
pub struct CommitSummary {
    pub id: String,
    pub short: String,
    pub subject: String,
    pub author: String,
}

#[derive(Clone)]
pub struct FileDiff {
    pub path: String,
    pub added: usize,
    pub removed: usize,
    /// (added, text) — context lines are skipped.
    pub lines: Vec<(bool, String)>,
    pub truncated: bool,
}

#[derive(Clone)]
pub struct CommitDiff {
    pub short: String,
    pub subject: String,
    pub author: String,
    pub files: Vec<FileDiff>,
    /// Total changed files, including any past MAX_FILES.
    pub total_files: usize,
}

pub struct GitLog {
    repo: Repository,
    pub commits: Vec<CommitSummary>,
    cache: HashMap<String, CommitDiff>,
}

impl GitLog {
    pub fn open(path: &Path) -> anyhow::Result<Self> {
        let repo = Repository::open(path)?;
        let mut revwalk = repo.revwalk()?;
        revwalk.push_head()?;
        revwalk.set_sorting(git2::Sort::TIME)?;
        let mut commits = Vec::new();
        for oid in revwalk.take(300) {
            let commit = repo.find_commit(oid?)?;
            commits.push(CommitSummary {
                id: commit.id().to_string(),
                short: short_id(&commit),
                subject: commit.summary().ok().flatten().unwrap_or("").to_string(),
                author: commit.author().name().unwrap_or("").to_string(),
            });
        }
        if commits.is_empty() {
            anyhow::bail!("no commits on HEAD");
        }
        Ok(Self {
            repo,
            commits,
            cache: HashMap::new(),
        })
    }

    /// The diff for a commit, computed on first request and cached.
    pub fn diff(&mut self, id: &str) -> Option<&CommitDiff> {
        if !self.cache.contains_key(id) {
            let diff = self.compute_diff(id);
            self.cache.insert(id.to_string(), diff);
        }
        self.cache.get(id)
    }

    fn compute_diff(&self, id: &str) -> CommitDiff {
        match self.compute_diff_inner(id) {
            Ok(diff) => diff,
            Err(error) => CommitDiff {
                short: id.chars().take(7).collect(),
                subject: format!("diff failed: {error}"),
                author: String::new(),
                files: Vec::new(),
                total_files: 0,
            },
        }
    }

    fn compute_diff_inner(&self, id: &str) -> anyhow::Result<CommitDiff> {
        let commit = self.repo.find_commit(Oid::from_str(id)?)?;
        let short = short_id(&commit);
        let subject = commit.summary().ok().flatten().unwrap_or("").to_string();
        let author = commit.author().name().unwrap_or("").to_string();

        let tree = commit.tree()?;
        let parent_tree = commit.parent(0).ok().and_then(|parent| parent.tree().ok());
        let mut options = git2::DiffOptions::new();
        options.context_lines(0);
        let diff =
            self.repo
                .diff_tree_to_tree(parent_tree.as_ref(), Some(&tree), Some(&mut options))?;

        let mut files = Vec::new();
        let mut total_files = 0usize;
        let mut total = 0usize;
        for index in 0..diff.deltas().len() {
            let delta = diff.get_delta(index).ok_or_else(|| anyhow::anyhow!("delta {index} missing"))?;
            let path = delta
                .new_file()
                .path()
                .or_else(|| delta.old_file().path())
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_else(|| "?".into());
            if delta.flags().is_binary() || delta.status() == Delta::Unmodified {
                continue;
            }
            total_files += 1;
            // Past either cap, count the file but skip the expensive patch
            // walk — we already have everything needed for display.
            if files.len() >= MAX_FILES || total > MAX_TOTAL_LINES {
                continue;
            }
            let mut file = FileDiff {
                path,
                added: 0,
                removed: 0,
                lines: Vec::new(),
                truncated: false,
            };
            if let Some(patch) = git2::Patch::from_diff(&diff, index)? {
                for hunk in 0..patch.num_hunks() {
                    for line_index in 0..patch.num_lines_in_hunk(hunk)? {
                        let line = patch.line_in_hunk(hunk, line_index)?;
                        match line.origin() {
                            '+' => file.added += 1,
                            '-' => file.removed += 1,
                            _ => continue,
                        }
                        if file.lines.len() < MAX_LINES_PER_FILE {
                            let text = String::from_utf8_lossy(line.content());
                            file.lines.push((
                                line.origin() == '+',
                                text.trim_end_matches('\n').to_string(),
                            ));
                        } else {
                            file.truncated = true;
                        }
                    }
                }
            }
            total += file.added + file.removed;
            files.push(file);
            if total > MAX_TOTAL_LINES {
                files.last_mut().unwrap().truncated = true;
            }
        }
        Ok(CommitDiff {
            short,
            subject,
            author,
            files,
            total_files,
        })
    }
}

fn short_id(commit: &git2::Commit) -> String {
    match commit.as_object().short_id() {
        Ok(buf) => String::from_utf8_lossy(buf.as_ref()).to_string(),
        Err(_) => commit.id().to_string()[..7].to_string(),
    }
}
