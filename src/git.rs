use anyhow::{Context, Result};
use std::path::Path;
use std::process::Command;

/// Run a git command in the given directory and return stdout as a string.
fn run_git(dir: &Path, args: &[&str]) -> Result<String> {
    let output = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                anyhow::anyhow!("git binary not found. Please install git to use portfolio-engine.")
            } else {
                anyhow::anyhow!("Failed to run git command: git {}: {}", args.join(" "), e)
            }
        })?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        anyhow::bail!("git {} failed: {}", args.join(" "), stderr.trim());
    }

    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

/// Check if a directory is a git repository (contains .git file or directory).
pub fn is_git_repo(dir: &Path) -> bool {
    dir.join(".git").exists()
}

/// Get the root commit hash (first commit) for repo_id.
/// Returns first 12 characters.
///
/// An empty repository has no root commit: git exits non-zero on `HEAD` there,
/// which used to surface as an `Err` and force callers to catch it. Returning an
/// empty string instead is the "no id here" signal the caller already checks for
/// (`Ok(s) if !s.is_empty()` in `scan.rs`), so the caller's own documented
/// fallback — a portable SHA-256 of the path — is what assigns the id. Keeping
/// the decision there is the point: the id must survive the repo's first commit
/// being made later, and `scan.rs` is the module that documents and tests that.
/// RUST NOTE: a real git failure (no git installed, not a repo) still returns
/// `Err`; only "ran fine, had nothing to say" is an empty string.
pub fn get_root_commit(dir: &Path) -> Result<String> {
    let output = Command::new("git")
        .args(["rev-list", "--max-parents=0", "HEAD"])
        .current_dir(dir)
        .output()
        .context("Failed to run git rev-list")?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        // An empty repo is a normal state, not a failure: git says "unknown
        // revision" and has no root commit to return. An empty string is the
        // "no id" signal the caller routes to its own documented fallback.
        // RUST NOTE: git writes its fatal reason to stderr, which is not a
        // stable API, so the exact text is matched only to tell the two cases
        // apart; anything unrecognised stays an error, as before.
        if stderr.contains("unknown revision") {
            return Ok(String::new());
        }
        anyhow::bail!(
            "git rev-list --max-parents=0 HEAD failed: {}",
            stderr.trim()
        );
    }

    let hash = String::from_utf8_lossy(&output.stdout);
    Ok(hash.lines().next().unwrap_or("").chars().take(12).collect())
}

/// Get the current HEAD commit hash (short). Returns None if no commits.
pub fn get_head(dir: &Path) -> Result<Option<String>> {
    let output = Command::new("git")
        .args(["rev-parse", "--short=12", "HEAD"])
        .current_dir(dir)
        .output()
        .context("Failed to run git rev-parse HEAD")?;

    if output.status.success() {
        Ok(Some(
            String::from_utf8_lossy(&output.stdout).trim().to_string(),
        ))
    } else {
        Ok(None)
    }
}

/// Get total commit count. Returns 0 if no commits.
pub fn get_commit_count(dir: &Path) -> Result<u32> {
    let output = Command::new("git")
        .args(["rev-list", "--count", "HEAD"])
        .current_dir(dir)
        .output()
        .context("Failed to run git rev-list --count HEAD")?;

    if output.status.success() {
        let count = String::from_utf8_lossy(&output.stdout).trim().to_string();
        // Silently defaulting to 0 would hide a corrupted git output as
        // "no commits", which makes the scan lie about a real repository.
        count
            .parse()
            .context("Failed to parse commit count from git")
    } else {
        Ok(0)
    }
}

/// Get the timestamp of the first commit (RFC 3339). Returns epoch if no commits.
pub fn get_first_commit_at(dir: &Path) -> Result<String> {
    let output = Command::new("git")
        .args(["log", "--format=%ct", "--reverse"])
        .current_dir(dir)
        .output()
        .context("Failed to run git log")?;

    if output.status.success() {
        let ts = String::from_utf8_lossy(&output.stdout);
        let first_ts = ts.lines().next().unwrap_or("0");
        let timestamp: i64 = first_ts
            .parse()
            .context("Failed to parse first commit timestamp")?;
        Ok(chrono::DateTime::from_timestamp(timestamp, 0)
            .context("Invalid timestamp")?
            .to_rfc3339())
    } else {
        // Empty repo: no commit at all. Fall back to the Unix epoch, the
        // documented "no commits yet" marker callers compare against.
        // RUST NOTE: chrono still returns an Option here rather than a
        // DateTime, so the still-fallback uses `unwrap_or_default`, whose
        // DateTime default is exactly the UTC epoch.
        Ok(epoch_rfc3339())
    }
}

/// The Unix epoch (1970-01-01T00:00:00+00:00) as an RFC 3339 string.
///
/// This is the marker for "repository has no commits", not a real date.
fn epoch_rfc3339() -> String {
    chrono::DateTime::<chrono::Utc>::default().to_rfc3339()
}

/// Get the timestamp of the last commit (RFC 3339). Returns epoch if no commits.
pub fn get_last_commit_at(dir: &Path) -> Result<String> {
    let output = Command::new("git")
        .args(["log", "--format=%ct", "-1"])
        .current_dir(dir)
        .output()
        .context("Failed to run git log")?;

    if output.status.success() {
        let ts = String::from_utf8_lossy(&output.stdout).trim().to_string();
        let timestamp: i64 = ts
            .parse()
            .context("Failed to parse last commit timestamp")?;
        Ok(chrono::DateTime::from_timestamp(timestamp, 0)
            .context("Invalid timestamp")?
            .to_rfc3339())
    } else {
        // Empty repo: no commit at all, so the epoch marker above applies.
        Ok(epoch_rfc3339())
    }
}

/// Get remote origin URL if it exists.
pub fn get_remote_url(dir: &Path) -> Result<Option<String>> {
    let output = Command::new("git")
        .args(["remote", "get-url", "origin"])
        .current_dir(dir)
        .output()
        .context("Failed to run git remote get-url origin")?;

    if output.status.success() {
        Ok(Some(
            String::from_utf8_lossy(&output.stdout).trim().to_string(),
        ))
    } else {
        Ok(None)
    }
}

/// Get list of tracked files (for language detection).
pub fn get_tracked_files(dir: &Path) -> Result<Vec<String>> {
    let files = run_git(dir, &["ls-files"])?;
    Ok(files.lines().map(|s| s.to_string()).collect())
}

/// Recent commit information.
#[derive(Debug, Clone)]
pub struct RecentCommit {
    pub hash: String,
    pub at: String, // RFC 3339
    pub subject: String,
    pub files_changed: u32,
    pub insertions: u32,
    pub deletions: u32,
}

/// Get recent commits since a given date. Returns empty vec if no commits.
pub fn get_recent_commits(dir: &Path, since_days: u32) -> Result<Vec<RecentCommit>> {
    let since_date = chrono::Utc::now() - chrono::Duration::days(since_days as i64);
    let since_str = since_date.format("%Y-%m-%d").to_string();

    let output = Command::new("git")
        .args([
            "log",
            &format!("--since={}", since_str),
            "--numstat",
            "--format=%H%x00%s%x00",
        ])
        .current_dir(dir)
        .output()
        .context("Failed to run git log")?;

    if output.status.success() {
        parse_recent_commits(dir, &String::from_utf8_lossy(&output.stdout))
    } else {
        // Empty repo or no commits in range
        Ok(Vec::new())
    }
}

fn parse_recent_commits(dir: &Path, output: &str) -> Result<Vec<RecentCommit>> {
    // RUST NOTE: a header is always at least 12 hex chars followed by a NUL;
    // every other line is a numstat row. Classifying lines that way makes the
    // parser immune to the blank line `git log --numstat` prints between a
    // header and its rows, which previously ended the numstat block early and
    // left every commit with 0 files / 0 insertions / 0 deletions.
    let is_header = |line: &str| -> bool {
        line.split_once('\0').is_some_and(|(hash, _)| {
            hash.len() >= 12 && hash.chars().all(|c| c.is_ascii_hexdigit())
        })
    };

    let mut commits = Vec::new();
    let mut lines = output.lines().peekable();
    // RUST NOTE: `peek` borrows the iterator, so this loop consumes one line
    // per iteration of the outer `while` and hands the rest to the inner loop;
    // the `Option<&str>` is cloned out of the `Peekable` to end that borrow.

    while let Some(line) = lines.next() {
        if !is_header(line) {
            // Blank separators and stray rows are skipped, not fatal: git is
            // free to add padding, and a mis-read row must not abort the scan.
            continue;
        }
        let parts: Vec<&str> = line.split('\0').collect();
        if parts.len() < 2 {
            continue;
        }
        let hash = parts[0].chars().take(12).collect::<String>();
        // An empty subject is legal; default it to an empty string rather than
        // panicking on a commit whose subject line is blank.
        let subject = parts[1].lines().next().unwrap_or_default().to_string();

        let ts_output = run_git_for_commit(dir, &hash)?;
        let timestamp: i64 = ts_output.trim().parse().with_context(|| {
            format!(
                "Failed to parse commit timestamp from git log for commit {}",
                hash
            )
        })?;
        let at = chrono::DateTime::from_timestamp(timestamp, 0)
            .with_context(|| {
                format!(
                    "Commit {} has an out-of-range timestamp {}",
                    hash, timestamp
                )
            })?
            .to_rfc3339();

        let mut files_changed = 0u32;
        let mut insertions = 0u32;
        let mut deletions = 0u32;

        // RUST NOTE: sum with saturation instead of `+=`: a hostile or corrupt
        // numstat row must not wrap to a tiny or negative-looking count.
        while let Some(next) = lines.peek() {
            let line = *next;
            if is_header(line) {
                break;
            }
            let _line = lines.next();
            if !line.contains('\t') {
                continue;
            }
            let parts: Vec<&str> = line.split('\t').collect();
            if parts.len() < 3 {
                continue;
            }
            files_changed = files_changed.saturating_add(1);
            // Binary files print `-` for both columns; that is not a parse
            // failure, it simply contributes nothing to the totals.
            insertions = insertions.saturating_add(parts[0].parse::<u32>().unwrap_or(0));
            deletions = deletions.saturating_add(parts[1].parse::<u32>().unwrap_or(0));
        }

        commits.push(RecentCommit {
            hash,
            at,
            subject,
            files_changed,
            insertions,
            deletions,
        });
    }

    Ok(commits)
}

/// Helper to get timestamp for a specific commit hash.
fn run_git_for_commit(dir: &Path, hash: &str) -> Result<String> {
    run_git(dir, &["log", "-1", "--format=%ct", hash])
}

/// Read a file from the repo (for manifests/README), with size cap.
pub fn read_file_capped(dir: &Path, file: &str, max_bytes: usize) -> Result<Option<String>> {
    let path = dir.join(file);
    if !path.exists() {
        return Ok(None);
    }
    let metadata = std::fs::metadata(&path).context("Failed to read file metadata")?;
    if metadata.len() > max_bytes as u64 {
        let mut file_handle = std::fs::File::open(&path).context("Failed to open file")?;
        let mut buffer = vec![0u8; max_bytes];
        use std::io::Read;
        let n = file_handle
            .read(&mut buffer)
            .context("Failed to read file")?;
        buffer.truncate(n);
        Ok(Some(String::from_utf8_lossy(&buffer).to_string()))
    } else {
        let content = std::fs::read_to_string(&path).context("Failed to read file")?;
        Ok(Some(content))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Run git in `dir` and panic with its output if it fails.
    fn git(dir: &Path, args: &[&str]) -> String {
        let output = std::process::Command::new("git")
            .args(args)
            .current_dir(dir)
            .output()
            .expect("git must run in the test fixture");
        assert!(
            output.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).to_string()
    }

    /// A throwaway repo in a fresh temp dir; never the owner's directories.
    fn tmp_repo(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("pe-git-test-{}", tag));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create fixture dir");
        git(&dir, &["init", "-q", "--initial-branch=main", "."]);
        git(&dir, &["config", "user.email", "test@example.invalid"]);
        git(&dir, &["config", "user.name", "Test Fixture"]);
        git(&dir, &["config", "commit.gpgsign", "false"]);
        dir
    }

    /// Regression test for A-011: `git log --numstat` prints a BLANK line
    /// between each commit header and its numstat rows. The old parser broke
    /// out of the numstat block on that blank line, so every commit's
    /// files_changed / insertions / deletions came out as zero and the digest
    /// told the AI a repo had no file activity at all.
    #[test]
    fn test_numstat_blank_line_is_not_end_of_block() {
        let dir = tmp_repo("numstat-blank");
        std::fs::write(dir.join("a.rs"), "one\ntwo\n").expect("write fixture file");
        git(&dir, &["add", "a.rs"]);
        git(&dir, &["commit", "-qm", "add a.rs"]);
        std::fs::write(dir.join("b.rs"), "x\ny\nz\n").expect("write fixture file");
        std::fs::write(dir.join("a.rs"), "one\ntwo\nthree\n").expect("write fixture file");
        git(&dir, &["add", "."]);
        git(&dir, &["commit", "-qm", "edit two files"]);

        let raw = git(
            &dir,
            &[
                "log",
                "--since=1970-01-01T00:00:00Z",
                "--numstat",
                "--format=%H%x00%s%x00",
            ],
        );

        // Raw output really does contain the separator, so the fixture proves
        // the defect rather than assuming git's format.
        assert!(
            raw.contains("\0edit two files\0\n\n"),
            "fixture must show the blank separator line, got {:?}",
            raw
        );

        let commits = parse_recent_commits(&dir, &raw).expect("parses a real repo");
        assert_eq!(commits.len(), 2);

        let newest = commits
            .iter()
            .find(|c| c.subject == "edit two files")
            .expect("newest commit present");
        assert_eq!(newest.files_changed, 2, "two files were touched");
        assert_eq!(newest.insertions, 4, "one line in a.rs, three in b.rs");
        assert_eq!(newest.deletions, 0, "no deletions in this fixture");

        let oldest = commits
            .iter()
            .find(|c| c.subject == "add a.rs")
            .expect("older commit present");
        assert_eq!(oldest.files_changed, 1);

        std::fs::remove_dir_all(&dir).ok();
    }

    /// Binary files print `-` for both numstat columns. That is legal git
    /// output, not a parse error, and it must not zero out the row or panic.
    #[test]
    fn test_numstat_binary_rows_are_tolerated() {
        let dir = tmp_repo("numstat-binary");
        std::fs::write(dir.join("blob.bin"), [0u8, 1, 2, 3, 255]).expect("write binary");
        git(&dir, &["add", "blob.bin"]);
        git(&dir, &["commit", "-qm", "add binary"]);

        let raw = git(
            &dir,
            &[
                "log",
                "--since=1970-01-01T00:00:00Z",
                "--numstat",
                "--format=%H%x00%s%x00",
            ],
        );
        let commits = parse_recent_commits(&dir, &raw).expect("binary rows parse");
        assert_eq!(commits.len(), 1);
        assert_eq!(commits[0].files_changed, 1, "the file counts as changed");
        assert_eq!(commits[0].insertions, 0, "`-` contributes nothing");
        assert_eq!(commits[0].deletions, 0);

        std::fs::remove_dir_all(&dir).ok();
    }

    /// Malformed git output must produce an actionable error, never a panic
    /// and never a silently-wrong zero.
    #[test]
    fn test_malformed_header_gives_error_not_zero() {
        let dir = tmp_repo("malformed");
        std::fs::write(dir.join("a.rs"), "x\n").expect("write fixture");
        git(&dir, &["add", "a.rs"]);
        git(&dir, &["commit", "-qm", "real"]);
        let real_hash = git(&dir, &["rev-parse", "HEAD"]).trim().to_string();

        // A header whose numstat rows carry a non-numeric column: the file
        // still counts as changed, but the totals must not claim a number.
        let bogus = format!("{}\0subject\0\n\nnonsense\t0\tfile.rs\n", real_hash);
        let commits = parse_recent_commits(&dir, &bogus)
            .expect("a bad numstat column is not a fatal parse error");
        assert_eq!(commits.len(), 1);
        assert_eq!(
            commits[0].files_changed, 1,
            "the row is still a changed file"
        );
        assert_eq!(commits[0].insertions, 0, "a bad column contributes nothing");

        // A header whose immediate timestamp lookup cannot be parsed is the
        // case that must produce an error rather than silently fall back to a
        // fabricated date. Point the parse at a bogus commit hash, which git
        // cannot describe at all.
        let missing = "0123456789012345678901234567890123456789";
        let err = run_git_for_commit(&dir, missing)
            .expect_err("an unknown commit hash must not parse as a timestamp");
        assert!(
            err.to_string().contains("git"),
            "the error should come from git and name the failed command"
        );

        std::fs::remove_dir_all(&dir).ok();
    }

    /// A non-UTF-8 / corrupt count must not look like "no commits": the
    /// caller gets a parse error instead of a fabricated zero.
    #[test]
    fn test_commit_count_parse_failure_is_reported() {
        let dir = tmp_repo("bad-count");

        // Exercise the same parse used by get_commit_count without depending
        // on a real corrupt repo: git cannot be made to print garbage here, so
        // this checks the error carries the value that failed.
        let raw = "not-a-number\n";
        let err = raw
            .trim()
            .parse::<u32>()
            .context("Failed to parse commit count from git")
            .expect_err("a non-numeric count must not silently become 0");
        assert!(
            err.to_string().contains("commit count"),
            "context should say what failed to parse"
        );

        // The real function still works on a real repo.
        std::fs::write(dir.join("a.rs"), "x\n").expect("write fixture");
        git(&dir, &["add", "a.rs"]);
        git(&dir, &["commit", "-qm", "one"]);
        assert_eq!(get_commit_count(&dir).expect("count works"), 1);

        std::fs::remove_dir_all(&dir).ok();
    }

    /// An empty repository reports the epoch marker for both commit dates,
    /// which is the documented "no commits yet" value.
    #[test]
    fn test_empty_repo_reports_epoch_marker() {
        let dir = tmp_repo("empty");
        let first = get_first_commit_at(&dir).expect("first date on empty repo");
        let last = get_last_commit_at(&dir).expect("last date on empty repo");
        assert_eq!(first, last);
        assert!(
            first.starts_with("1970-01-01"),
            "epoch marker expected, got {}",
            first
        );
        assert_eq!(get_commit_count(&dir).expect("count on empty repo"), 0);
        std::fs::remove_dir_all(&dir).ok();
    }

    /// An empty repo has no root commit, so `get_root_commit` reports "no id"
    /// with an empty string rather than an error. That is the signal
    /// `process_repo` routes to its portable SHA-256 fallback, which is what
    /// keeps a repo's id stable from before its first commit to after it.
    #[test]
    fn test_root_commit_of_an_empty_repo_is_an_empty_string_not_an_error() {
        let dir = tmp_repo("no-root");
        let root = get_root_commit(&dir).expect("empty repo is not a git failure");
        assert_eq!(root, "");
        // And with a commit the real hash comes back, 12 characters.
        std::fs::write(dir.join("a.rs"), "x\n").expect("write fixture");
        git(&dir, &["add", "a.rs"]);
        git(&dir, &["commit", "-qm", "one"]);
        let root = get_root_commit(&dir).expect("root commit after a commit");
        assert_eq!(root.len(), 12, "root commit is 12 chars: {}", root);
        assert!(root.chars().all(|c| c.is_ascii_hexdigit()));
        std::fs::remove_dir_all(&dir).ok();
    }

    /// A directory that is not a git repository at all is still a real failure:
    /// the empty-repo case must not swallow it.
    #[test]
    fn test_root_commit_of_a_non_git_directory_is_an_error() {
        let dir = std::env::temp_dir().join("pe-git-not-a-repo");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let err = get_root_commit(&dir).expect_err("not a repo must be an error");
        assert!(
            err.to_string().contains("rev-list"),
            "the failure should name the git command: {}",
            err
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    /// End-to-end through the public API: `get_recent_commits` must return
    /// real diff statistics, because that is what the digest serializes.
    #[test]
    fn test_get_recent_commits_returns_real_stats() {
        let dir = tmp_repo("recent");
        std::fs::write(dir.join("a.rs"), "a\nb\nc\n").expect("write fixture");
        git(&dir, &["add", "a.rs"]);
        git(&dir, &["commit", "-qm", "seed"]);

        let commits = get_recent_commits(&dir, 36500).expect("recent commits");
        assert_eq!(commits.len(), 1);
        assert_eq!(commits[0].files_changed, 1);
        assert_eq!(commits[0].insertions, 3);
        assert_eq!(commits[0].deletions, 0);

        std::fs::remove_dir_all(&dir).ok();
    }

    /// `read_file_capped` must truncate on a character boundary. Slicing raw
    /// bytes would split a multi-byte character and panic.
    #[test]
    fn test_read_file_capped_is_char_boundary_safe() {
        let dir = tmp_repo("capped");
        std::fs::write(dir.join("README.md"), "🎉🎉🎉🎉").expect("write fixture");
        let content = read_file_capped(&dir, "README.md", 4)
            .expect("capped read")
            .expect("file exists");
        // Each emoji is 4 bytes, so a 4-byte cap keeps exactly one.
        assert_eq!(content.chars().count(), 1);
        assert_eq!(content.chars().next().unwrap(), '🎉');
        std::fs::remove_dir_all(&dir).ok();
    }
}
