use serde_json::{json, Value};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

static NEXT_ID: AtomicU64 = AtomicU64::new(0);

fn command(program: &str) -> Command {
    let mut command = Command::new(program);
    command
        .env(
            "GIT_CONFIG_GLOBAL",
            if cfg!(windows) { "NUL" } else { "/dev/null" },
        )
        .env("GIT_CONFIG_NOSYSTEM", "1");
    command
}

struct Fixture {
    root: PathBuf,
    repo: PathBuf,
    store: PathBuf,
    remote: PathBuf,
}

impl Fixture {
    fn new(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!(
            "prov-notes-{name}-{}-{}",
            std::process::id(),
            NEXT_ID.fetch_add(1, Ordering::Relaxed)
        ));
        let repo = root.join("repo");
        let store = root.join("store");
        let remote = root.join("remote.git");
        fs::create_dir_all(&repo).unwrap();
        git(&root, &["init", "--bare", remote.to_str().unwrap()]);
        git(&repo, &["init"]);
        git(&repo, &["config", "user.name", "Test User"]);
        git(&repo, &["config", "user.email", "test@example.invalid"]);
        git(
            &repo,
            &["remote", "add", "origin", remote.to_str().unwrap()],
        );
        fs::write(repo.join("tracked.txt"), "base\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-m", "initial"]);
        Self {
            root,
            repo,
            store,
            remote,
        }
    }

    fn cli(&self, args: &[&str]) -> Output {
        command(env!("CARGO_BIN_EXE_prov-hook"))
            .args(args)
            .env("PROV_HOME", &self.store)
            .env("CODEX_HOME", self.root.join("codex"))
            .env("COPILOT_HOME", self.root.join("copilot"))
            .output()
            .unwrap()
    }

    fn head(&self) -> String {
        output(&self.repo, &["rev-parse", "HEAD"])
    }

    fn make_note(&self, text: &str) -> String {
        fs::write(self.repo.join("tracked.txt"), format!("base\n{text}\n")).unwrap();
        git(&self.repo, &["add", "."]);
        git(&self.repo, &["commit", "-m", "add test line"]);
        let derived = self.cli(&[
            "derive",
            "--repo",
            self.repo.to_str().unwrap(),
            "--commit",
            "HEAD",
        ]);
        assert!(
            derived.status.success(),
            "{}",
            String::from_utf8_lossy(&derived.stderr)
        );
        let note = self.cli(&[
            "write-note",
            "--repo",
            self.repo.to_str().unwrap(),
            "--commit",
            "HEAD",
        ]);
        assert!(
            note.status.success(),
            "{}",
            String::from_utf8_lossy(&note.stderr)
        );
        self.head()
    }

    fn seed_capture_history(&self) {
        let payload = json!({
            "hook_event_name":"Stop",
            "session_id":"local-test-session",
            "cwd":self.repo,
            "tool_use_id":"local-test-tool-call",
        });
        let mut child = command(env!("CARGO_BIN_EXE_prov-hook"))
            .args(["codex"])
            .current_dir(&self.repo)
            .env("PROV_HOME", &self.store)
            .env("PROV_NO_AUTODERIVE", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(payload.to_string().as_bytes())
            .unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn drop_root(self) {
        let _ = fs::remove_dir_all(self.root);
    }
}

fn git(repo: &Path, args: &[&str]) {
    let output = command("git")
        .args(args)
        .current_dir(repo)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {:?}: {}",
        args,
        String::from_utf8_lossy(&output.stderr)
    );
}

fn git_with_store(repo: &Path, args: &[&str], store: &Path) {
    let output = command("git")
        .args(args)
        .current_dir(repo)
        .env("PROV_HOME", store)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {:?}: {}",
        args,
        String::from_utf8_lossy(&output.stderr)
    );
}

fn output(repo: &Path, args: &[&str]) -> String {
    let output = command("git")
        .args(args)
        .current_dir(repo)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {:?}: {}",
        args,
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

#[cfg(unix)]
fn make_executable(path: &Path) {
    use std::os::unix::fs::PermissionsExt;

    let mut permissions = fs::metadata(path).unwrap().permissions();
    permissions.set_mode(permissions.mode() | 0o111);
    fs::set_permissions(path, permissions).unwrap();
}

#[cfg(not(unix))]
fn make_executable(_path: &Path) {}

fn derive_and_note(repo: &Path, store: &Path, revision: &str) {
    let derived = command(env!("CARGO_BIN_EXE_prov-hook"))
        .args([
            "derive",
            "--repo",
            repo.to_str().unwrap(),
            "--commit",
            revision,
        ])
        .env("PROV_HOME", store)
        .output()
        .unwrap();
    assert!(
        derived.status.success(),
        "{}",
        String::from_utf8_lossy(&derived.stderr)
    );
    let note = command(env!("CARGO_BIN_EXE_prov-hook"))
        .args([
            "write-note",
            "--repo",
            repo.to_str().unwrap(),
            "--commit",
            revision,
        ])
        .env("PROV_HOME", store)
        .output()
        .unwrap();
    assert!(
        note.status.success(),
        "{}",
        String::from_utf8_lossy(&note.stderr)
    );
}

fn replace_note_json(repo: &Path, commit: &str, note: &Value) {
    let bytes = serde_json::to_vec_pretty(note).unwrap();
    let mut child = command("git")
        .current_dir(repo)
        .args([
            "-c",
            "user.name=Test User",
            "-c",
            "user.email=test@example.invalid",
            "notes",
            "--ref=prov",
            "add",
            "--force",
            "-F",
            "-",
            commit,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(&bytes).unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "git notes add: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn assert_only_allowlisted_keys(value: &Value) {
    const ALLOWED: &[&str] = &[
        "schemaVersion",
        "repoId",
        "commit",
        "algorithmVersion",
        "lineSurvivalVersion",
        "derivedAt",
        "tools",
        "adapterId",
        "toolId",
        "counts",
        "eligible",
        "ai_direct",
        "ai_strong",
        "ai_probable",
        "mixed",
        "unknown",
        "excluded",
        "deterministicPct",
        "linkedPct",
        "coverageBand",
        "files",
        "path",
        "ranges",
        "startLine",
        "endLine",
        "endLineExclusive",
        "category",
        "score",
        "confidenceBand",
        "primaryBasis",
        "supportingBasis",
        "limitingBasis",
        "operation",
        "algorithmProfile",
        "scoreProfile",
        "exclusionClassifier",
        "exclusionReason",
        "priorAiOrigin",
        "originCommit",
        "originLine",
        "overlap",
    ];
    match value {
        Value::Object(object) => {
            for (key, child) in object {
                assert!(
                    ALLOWED.contains(&key.as_str()),
                    "unexpected note key: {key}"
                );
                assert_only_allowlisted_keys(child);
            }
        }
        Value::Array(items) => items.iter().for_each(assert_only_allowlisted_keys),
        _ => {}
    }
}

#[test]
fn write_note_uses_v1_projection_and_excludes_source_and_session_material() {
    let fixture = Fixture::new("projection");
    let absolute_path = fixture.repo.to_string_lossy().to_string();
    let session_id = "private-session-id-should-never-leave";
    let source = "private-source-line-should-never-leave";
    let sha = fixture.make_note(source);
    let before_repeat = output(&fixture.repo, &["notes", "--ref=prov", "show", &sha]);
    let repeated = fixture.cli(&[
        "write-note",
        "--repo",
        fixture.repo.to_str().unwrap(),
        "--commit",
        &sha,
    ]);
    assert!(
        repeated.status.success(),
        "{}",
        String::from_utf8_lossy(&repeated.stderr)
    );
    assert!(String::from_utf8_lossy(&repeated.stdout).contains("already up to date"));
    assert_eq!(
        output(&fixture.repo, &["notes", "--ref=prov", "show", &sha]),
        before_repeat
    );
    let report_output = fixture.cli(&[
        "show",
        "--repo",
        fixture.repo.to_str().unwrap(),
        "--commit",
        &sha,
        "--json",
    ]);
    assert!(report_output.status.success());
    let report: Value = serde_json::from_slice(&report_output.stdout).unwrap();
    let repo_id = report["repo_id"].as_str().unwrap();
    let sidecar_path = fixture
        .store
        .join("repos")
        .join(repo_id)
        .join("commits")
        .join(format!("{sha}.lines.json"));
    let sidecar = json!({
        "schema": "prov.lines/0.1",
        "line_survival_version": "unobserved-position-mapped-v5",
        "repo_id": repo_id,
        "commit": sha,
        "totals": {"e":1,"ai_direct":1,"ai_strong":0,"ai_probable":0,"mixed":0,"unknown":0},
        "files": [{"path":"tracked.txt","lines":[{"line":2,"hash":"abcdef0123456789","label":"d"}]}],
        "attributions": [{
            "path":"tracked.txt","startLine":2,"endLine":2,"endLineExclusive":3,
            "category":"ai_direct","score":0.99,"confidenceBand":"high",
            "primaryBasis":"DIRECT_AGENT_PATCH","supportingBasis":[],"limitingBasis":[],
            "source":{"adapterId":"vscode-copilot","toolId":"vscode-copilot","sessionRef":session_id},
            "operation":"apply_patch","algorithmProfile":"deterministic-v1","scoreProfile":"score-v1",
            "exclusionClassifier":"exclusion-v1","exclusionReason":"SENSITIVE_FILE",
            "priorAiOrigin":{"originCommit":"0123456789012345678901234567890123456789","originLine":1,"overlap":0.5},
            "prompt":"private prompt text","command":"private command text","eventId":"private-event-id"
        }]
    });
    let sidecar_bytes = serde_json::to_vec(&sidecar).unwrap();
    fs::write(&sidecar_path, &sidecar_bytes).unwrap();
    let rewrite_note = fixture.cli(&[
        "write-note",
        "--repo",
        fixture.repo.to_str().unwrap(),
        "--commit",
        &sha,
        "--replace",
    ]);
    assert!(
        rewrite_note.status.success(),
        "{}",
        String::from_utf8_lossy(&rewrite_note.stderr)
    );
    let serialized = output(&fixture.repo, &["notes", "--ref=prov", "show", &sha]);
    let note: Value = serde_json::from_str(&serialized).unwrap();
    assert_eq!(note["schemaVersion"], 1);
    assert_eq!(note["commit"], sha);
    assert_only_allowlisted_keys(&note);
    assert!(!serialized.contains(source));
    assert!(!serialized.contains(session_id));
    assert!(!serialized.contains(&absolute_path));
    assert!(!serialized.contains("abcdef0123456789"));
    assert!(!serialized.contains("private prompt text"));
    assert!(!serialized.contains("private command text"));
    assert!(!serialized.contains("private-event-id"));
    assert_eq!(fs::read(sidecar_path).unwrap(), sidecar_bytes);
    assert_eq!(note["tools"][0]["adapterId"], "vscode-copilot");
    assert_eq!(note["files"][0]["ranges"][0]["operation"], "apply_patch");
    let file_counts = &note["files"][0]["counts"];
    let eligible = file_counts["eligible"].as_u64().unwrap();
    let direct = file_counts["ai_direct"].as_u64().unwrap();
    let strong = file_counts["ai_strong"].as_u64().unwrap();
    let probable = file_counts["ai_probable"].as_u64().unwrap();
    let mixed = file_counts["mixed"].as_u64().unwrap();
    let deterministic = ((direct + strong) * 1000 + eligible / 2).checked_div(eligible);
    let linked = ((direct + strong + probable + mixed) * 1000 + eligible / 2).checked_div(eligible);
    assert_eq!(
        file_counts["deterministicPct"],
        deterministic.map_or(Value::Null, |value| json!(value as f64 / 10.0))
    );
    assert_eq!(
        file_counts["linkedPct"],
        linked.map_or(Value::Null, |value| json!(value as f64 / 10.0))
    );
    assert!(note["files"].as_array().is_some());
    assert!(note["derivedAt"].as_u64().is_some());
    fixture.drop_root();
}

#[test]
fn push_notes_pushes_only_the_notes_ref_and_fetch_notes_restores_it() {
    let fixture = Fixture::new("push-fetch");
    let sha = fixture.make_note("portable line");
    let push = fixture.cli(&["push-notes", "--repo", fixture.repo.to_str().unwrap()]);
    assert!(
        push.status.success(),
        "{}",
        String::from_utf8_lossy(&push.stderr)
    );
    let remote_refs = output(
        &fixture.root,
        &["--git-dir", fixture.remote.to_str().unwrap(), "show-ref"],
    );
    assert!(remote_refs.contains("refs/notes/prov"));
    assert!(!remote_refs.contains("refs/heads/"));

    let clone = fixture.root.join("clone");
    git(
        &fixture.root,
        &[
            "clone",
            fixture.remote.to_str().unwrap(),
            clone.to_str().unwrap(),
        ],
    );
    let fetched = command(env!("CARGO_BIN_EXE_prov-hook"))
        .args(["fetch-notes", "--repo", clone.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(
        fetched.status.success(),
        "{}",
        String::from_utf8_lossy(&fetched.stderr)
    );
    assert!(!output(&clone, &["notes", "--ref=prov", "show", &sha]).is_empty());
    fixture.drop_root();
}

#[test]
fn push_merges_remote_notes_from_two_clones_and_prefers_newer_same_commit_note() {
    let fixture = Fixture::new("merge-clones");
    git(&fixture.repo, &["push", "origin", "HEAD:refs/heads/test"]);
    let left = fixture.root.join("left");
    let right = fixture.root.join("right");
    git(
        &fixture.root,
        &[
            "clone",
            "--branch",
            "test",
            fixture.remote.to_str().unwrap(),
            left.to_str().unwrap(),
        ],
    );
    git(
        &fixture.root,
        &[
            "clone",
            "--branch",
            "test",
            fixture.remote.to_str().unwrap(),
            right.to_str().unwrap(),
        ],
    );
    for repo in [&left, &right] {
        git(repo, &["config", "user.name", "Merge Test"]);
        git(repo, &["config", "user.email", "merge@example.invalid"]);
    }
    let left_store = fixture.root.join("left-store");
    let right_store = fixture.root.join("right-store");
    fs::write(left.join("left.txt"), "left contribution\n").unwrap();
    git(&left, &["add", "."]);
    git(&left, &["commit", "-m", "left commit"]);
    let left_sha = output(&left, &["rev-parse", "HEAD"]);
    derive_and_note(&left, &left_store, "HEAD");
    git(&left, &["push", "origin", "HEAD:refs/heads/left"]);
    let left_notes_push = command(env!("CARGO_BIN_EXE_prov-hook"))
        .args(["push-notes", "--repo", left.to_str().unwrap()])
        .env("PROV_HOME", &left_store)
        .output()
        .unwrap();
    assert!(
        left_notes_push.status.success(),
        "{}",
        String::from_utf8_lossy(&left_notes_push.stderr)
    );

    git(
        &right,
        &[
            "fetch",
            "origin",
            "refs/heads/left:refs/remotes/origin/left",
        ],
    );
    fs::write(right.join("right.txt"), "right contribution\n").unwrap();
    git(&right, &["add", "."]);
    git(&right, &["commit", "-m", "right commit"]);
    let right_sha = output(&right, &["rev-parse", "HEAD"]);
    derive_and_note(&right, &right_store, &right_sha);
    derive_and_note(&right, &right_store, &left_sha);
    let right_same_commit: Value =
        serde_json::from_str(&output(&right, &["notes", "--ref=prov", "show", &left_sha])).unwrap();
    let right_time = right_same_commit["derivedAt"].as_u64().unwrap();

    let prior_remote = command("git")
        .args([
            "fetch",
            "origin",
            "refs/notes/prov:refs/notes/remote-before",
        ])
        .current_dir(&right)
        .output()
        .unwrap();
    assert!(prior_remote.status.success());
    let old_same_commit: Value = serde_json::from_str(&output(
        &right,
        &["notes", "--ref=refs/notes/remote-before", "show", &left_sha],
    ))
    .unwrap();
    let old_time = old_same_commit["derivedAt"].as_u64().unwrap();

    let push = command(env!("CARGO_BIN_EXE_prov-hook"))
        .args(["push-notes", "--repo", right.to_str().unwrap()])
        .env("PROV_HOME", &right_store)
        .output()
        .unwrap();
    assert!(
        push.status.success(),
        "{}",
        String::from_utf8_lossy(&push.stderr)
    );
    let merged_same: Value =
        serde_json::from_str(&output(&right, &["notes", "--ref=prov", "show", &left_sha])).unwrap();
    assert!(merged_same["derivedAt"].as_u64().unwrap() >= old_time);
    assert_eq!(
        merged_same["derivedAt"].as_u64().unwrap(),
        right_time.max(old_time)
    );
    assert!(!output(&right, &["notes", "--ref=prov", "show", &right_sha]).is_empty());

    git(
        &right,
        &["fetch", "origin", "refs/notes/prov:refs/notes/verify"],
    );
    let remote_same: Value = serde_json::from_str(&output(
        &right,
        &["notes", "--ref=refs/notes/verify", "show", &left_sha],
    ))
    .unwrap();
    assert_eq!(remote_same["derivedAt"], merged_same["derivedAt"]);
    fixture.drop_root();
}

#[test]
fn pending_derive_worker_writes_a_note_after_commit() {
    let fixture = Fixture::new("worker-note");
    fixture.seed_capture_history();
    fs::write(fixture.repo.join("tracked.txt"), "base\ncommitted line\n").unwrap();
    git(&fixture.repo, &["add", "."]);
    git(&fixture.repo, &["commit", "-m", "captured commit"]);
    let sha = fixture.head();
    let event = command(env!("CARGO_BIN_EXE_prov-hook"))
        .args([
            "git-event",
            "post-commit",
            "--repo",
            fixture.repo.to_str().unwrap(),
        ])
        .current_dir(&fixture.repo)
        .env("PROV_HOME", &fixture.store)
        .output()
        .unwrap();
    assert!(event.status.success());
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
    loop {
        let note = command("git")
            .args(["notes", "--ref=prov", "show", &sha])
            .current_dir(&fixture.repo)
            .output()
            .unwrap();
        if note.status.success() {
            let value: Value = serde_json::from_slice(&note.stdout).unwrap();
            assert_eq!(value["schemaVersion"], 1);
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "derive worker did not create a note"
        );
        std::thread::sleep(std::time::Duration::from_millis(30));
    }
    fixture.drop_root();
}

#[test]
fn amend_and_rebase_create_notes_for_the_rewritten_commits() {
    let fixture = Fixture::new("rewrites");
    fixture.seed_capture_history();
    let installed = fixture.cli(&["install-git", "--repo", fixture.repo.to_str().unwrap()]);
    assert!(installed.status.success());

    fs::write(fixture.repo.join("tracked.txt"), "base\namend target\n").unwrap();
    git(&fixture.repo, &["add", "."]);
    git_with_store(
        &fixture.repo,
        &["commit", "-m", "before amend"],
        &fixture.store,
    );
    let before_amend = fixture.head();
    fs::write(fixture.repo.join("tracked.txt"), "base\namended target\n").unwrap();
    git(&fixture.repo, &["add", "."]);
    git_with_store(
        &fixture.repo,
        &["commit", "--amend", "-m", "after amend"],
        &fixture.store,
    );
    let amended = fixture.head();
    assert_ne!(before_amend, amended);
    wait_for_note(&fixture.repo, &amended);

    let base_branch = output(&fixture.repo, &["branch", "--show-current"]);
    git(&fixture.repo, &["checkout", "-b", "topic"]);
    fs::write(fixture.repo.join("topic.txt"), "topic line\n").unwrap();
    git(&fixture.repo, &["add", "."]);
    git_with_store(
        &fixture.repo,
        &["commit", "-m", "topic change"],
        &fixture.store,
    );
    git(&fixture.repo, &["checkout", &base_branch]);
    fs::write(fixture.repo.join("base.txt"), "base line\n").unwrap();
    git(&fixture.repo, &["add", "."]);
    git_with_store(
        &fixture.repo,
        &["commit", "-m", "base change"],
        &fixture.store,
    );
    git(&fixture.repo, &["checkout", "topic"]);
    git_with_store(&fixture.repo, &["rebase", &base_branch], &fixture.store);
    let rebased = fixture.head();
    wait_for_note(&fixture.repo, &rebased);
    fixture.drop_root();
}

fn wait_for_note(repo: &Path, commit: &str) -> Value {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
    loop {
        let note = command("git")
            .args(["notes", "--ref=prov", "show", commit])
            .current_dir(repo)
            .output()
            .unwrap();
        if note.status.success() {
            return serde_json::from_slice(&note.stdout).unwrap();
        }
        assert!(
            std::time::Instant::now() < deadline,
            "no note written for {commit}"
        );
        std::thread::sleep(std::time::Duration::from_millis(30));
    }
}

#[test]
fn pre_push_prepares_a_missing_note_for_a_just_committed_change() {
    let fixture = Fixture::new("immediate-push");
    git(&fixture.repo, &["push", "origin", "HEAD:refs/heads/test"]);
    git(
        &fixture.repo,
        &["config", "prov.notesPrepareTimeoutMs", "10000"],
    );
    let enabled = fixture.cli(&["enable", "--repo", fixture.repo.to_str().unwrap()]);
    assert!(
        enabled.status.success(),
        "{}",
        String::from_utf8_lossy(&enabled.stderr)
    );
    fs::write(
        fixture.repo.join("tracked.txt"),
        "base\nnew immediately pushed line\n",
    )
    .unwrap();
    git(&fixture.repo, &["add", "."]);
    git(
        &fixture.repo,
        &["commit", "-m", "commit then immediate push"],
    );
    let sha = fixture.head();
    let pushed = command("git")
        .args(["push", "origin", "HEAD:refs/heads/test"])
        .current_dir(&fixture.repo)
        .env("PROV_HOME", &fixture.store)
        .output()
        .unwrap();
    assert!(
        pushed.status.success(),
        "{}",
        String::from_utf8_lossy(&pushed.stderr)
    );
    let note = output(&fixture.repo, &["notes", "--ref=prov", "show", &sha]);
    let note: Value = serde_json::from_str(&note).unwrap();
    assert_eq!(note["schemaVersion"], 1);
    let remote_refs = output(
        &fixture.root,
        &["--git-dir", fixture.remote.to_str().unwrap(), "show-ref"],
    );
    assert!(remote_refs.contains("refs/notes/prov"));
    fixture.drop_root();
}

#[test]
fn push_fails_open_when_repo_resolution_fails_and_pre_push_hook_returns_zero() {
    let fixture = Fixture::new("push-invalid-repo");
    git(&fixture.repo, &["push", "origin", "HEAD:refs/heads/test"]);
    let bogus_repo = fixture.root.join("not-a-repository");
    fs::create_dir_all(&bogus_repo).unwrap();
    let direct = command(env!("CARGO_BIN_EXE_prov-hook"))
        .args(["push-notes", "--repo", bogus_repo.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(direct.status.success());
    assert!(String::from_utf8_lossy(&direct.stdout).contains("warning:"));

    let installed = fixture.cli(&["install-git", "--repo", fixture.repo.to_str().unwrap()]);
    assert!(installed.status.success());
    let hook_dir = output(&fixture.repo, &["rev-parse", "--git-path", "hooks"]);
    let hook_path = fixture.repo.join(hook_dir).join("pre-push");
    let original = fs::read_to_string(&hook_path).unwrap();
    let bogus = bogus_repo.to_string_lossy().replace('\\', "/");
    let hook = original.replacen(
        "#!/bin/sh\n",
        &format!(
            "#!/bin/sh\ncd '{bogus}'\nunset GIT_DIR GIT_WORK_TREE GIT_PREFIX GIT_COMMON_DIR\n"
        ),
        1,
    );
    fs::write(&hook_path, hook).unwrap();
    fs::write(
        fixture.repo.join("tracked.txt"),
        "base\npush after invalid repo\n",
    )
    .unwrap();
    git(&fixture.repo, &["add", "."]);
    git(&fixture.repo, &["commit", "-m", "fail-open pre-push hook"]);
    let pushed = command("git")
        .args(["push", "origin", "HEAD:refs/heads/test"])
        .current_dir(&fixture.repo)
        .output()
        .unwrap();
    assert!(
        pushed.status.success(),
        "{}{}",
        String::from_utf8_lossy(&pushed.stdout),
        String::from_utf8_lossy(&pushed.stderr)
    );
    assert!(
        String::from_utf8_lossy(&pushed.stdout).contains("warning:")
            || String::from_utf8_lossy(&pushed.stderr).contains("warning:")
    );
    fixture.drop_root();
}

#[test]
fn push_writes_notes_for_thirty_prederived_commits_with_default_budget() {
    let fixture = Fixture::new("thirty-derived");
    git(&fixture.repo, &["push", "origin", "HEAD:refs/heads/test"]);
    let base = fixture.head();
    for index in 0..30 {
        let path = fixture.repo.join("tracked.txt");
        let mut content = fs::read_to_string(&path).unwrap();
        content.push_str(&format!("commit {index}\n"));
        fs::write(path, content).unwrap();
        git(&fixture.repo, &["add", "."]);
        git(&fixture.repo, &["commit", "-m", &format!("commit {index}")]);
    }
    let range = format!("{base}..HEAD");
    let derived = fixture.cli(&[
        "derive",
        "--repo",
        fixture.repo.to_str().unwrap(),
        "--range",
        &range,
    ]);
    assert!(
        derived.status.success(),
        "{}",
        String::from_utf8_lossy(&derived.stderr)
    );
    assert!(output(&fixture.repo, &["notes", "--ref=prov", "list"]).is_empty());
    let enabled = fixture.cli(&["install-git", "--repo", fixture.repo.to_str().unwrap()]);
    assert!(enabled.status.success());

    let started = Instant::now();
    let pushed = command("git")
        .args(["push", "origin", "HEAD:refs/heads/test"])
        .current_dir(&fixture.repo)
        .env("PROV_HOME", &fixture.store)
        .output()
        .unwrap();
    let elapsed = started.elapsed();
    assert!(
        pushed.status.success(),
        "{}{}",
        String::from_utf8_lossy(&pushed.stdout),
        String::from_utf8_lossy(&pushed.stderr)
    );
    assert!(
        elapsed < Duration::from_secs(5),
        "push hook took {elapsed:?}"
    );
    let commits = output(&fixture.repo, &["rev-list", &range]);
    assert_eq!(commits.lines().count(), 30);
    for commit in commits.lines() {
        assert!(
            !output(&fixture.repo, &["notes", "--ref=prov", "show", commit]).is_empty(),
            "missing local note for {commit}"
        );
        assert!(
            !output(
                &fixture.root,
                &[
                    "--git-dir",
                    fixture.remote.to_str().unwrap(),
                    "notes",
                    "--ref=prov",
                    "show",
                    commit
                ]
            )
            .is_empty(),
            "missing remote note for {commit}"
        );
    }
    assert!(!output(&fixture.repo, &["notes", "--ref=prov", "show", "HEAD"]).is_empty());
    fixture.drop_root();
}

#[test]
fn write_note_and_derive_worker_replace_older_algorithm_notes() {
    let fixture = Fixture::new("older-algorithm");
    let direct_sha = fixture.make_note("direct older algorithm");
    let mut direct_note: Value = serde_json::from_str(&output(
        &fixture.repo,
        &["notes", "--ref=prov", "show", &direct_sha],
    ))
    .unwrap();
    direct_note["algorithmVersion"] = json!("deterministic-v0");
    replace_note_json(&fixture.repo, &direct_sha, &direct_note);
    let rewritten = fixture.cli(&[
        "write-note",
        "--repo",
        fixture.repo.to_str().unwrap(),
        "--commit",
        &direct_sha,
    ]);
    assert!(
        rewritten.status.success(),
        "{}",
        String::from_utf8_lossy(&rewritten.stderr)
    );
    let current: Value = serde_json::from_str(&output(
        &fixture.repo,
        &["notes", "--ref=prov", "show", &direct_sha],
    ))
    .unwrap();
    assert_eq!(current["algorithmVersion"], "deterministic-v1");

    fixture.seed_capture_history();
    fs::write(fixture.repo.join("tracked.txt"), "base\nworker rederive\n").unwrap();
    git(&fixture.repo, &["add", "."]);
    git(&fixture.repo, &["commit", "-m", "worker rederive commit"]);
    let worker_sha = fixture.head();
    let derived = fixture.cli(&[
        "derive",
        "--repo",
        fixture.repo.to_str().unwrap(),
        "--commit",
        &worker_sha,
    ]);
    assert!(
        derived.status.success(),
        "{}",
        String::from_utf8_lossy(&derived.stderr)
    );
    let report = fixture.cli(&[
        "show",
        "--repo",
        fixture.repo.to_str().unwrap(),
        "--commit",
        &worker_sha,
        "--json",
    ]);
    let report: Value = serde_json::from_slice(&report.stdout).unwrap();
    let repo_id = report["repo_id"].as_str().unwrap();
    let report_path = fixture
        .store
        .join("repos")
        .join(repo_id)
        .join("commits")
        .join(format!("{worker_sha}.json"));
    let line_path = fixture
        .store
        .join("repos")
        .join(repo_id)
        .join("commits")
        .join(format!("{worker_sha}.lines.json"));
    let first_note = fixture.cli(&[
        "write-note",
        "--repo",
        fixture.repo.to_str().unwrap(),
        "--commit",
        &worker_sha,
    ]);
    assert!(first_note.status.success());
    let mut old_note: Value = serde_json::from_str(&output(
        &fixture.repo,
        &["notes", "--ref=prov", "show", &worker_sha],
    ))
    .unwrap();
    old_note["algorithmVersion"] = json!("deterministic-v0");
    replace_note_json(&fixture.repo, &worker_sha, &old_note);
    fs::remove_file(report_path).unwrap();
    fs::remove_file(line_path).unwrap();
    let event = command(env!("CARGO_BIN_EXE_prov-hook"))
        .args([
            "git-event",
            "post-commit",
            "--repo",
            fixture.repo.to_str().unwrap(),
        ])
        .current_dir(&fixture.repo)
        .env("PROV_HOME", &fixture.store)
        .output()
        .unwrap();
    assert!(event.status.success());
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        let current: Value = serde_json::from_str(&output(
            &fixture.repo,
            &["notes", "--ref=prov", "show", &worker_sha],
        ))
        .unwrap();
        if current["algorithmVersion"] == "deterministic-v1" {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "derive worker did not replace old algorithm note"
        );
        std::thread::sleep(Duration::from_millis(30));
    }
    fixture.drop_root();
}

#[test]
fn notes_push_fails_open_by_default_and_strict_mode_blocks_the_branch_push() {
    let fixture = Fixture::new("push-fail-open");
    let receiver_hook = fixture.remote.join("hooks").join("pre-receive");
    fs::write(&receiver_hook, "#!/bin/sh\nwhile read old new ref; do [ \"$ref\" = \"refs/notes/prov\" ] && exit 1; done\nexit 0\n").unwrap();
    make_executable(&receiver_hook);
    let first = fixture.make_note("first line");
    let push_output = fixture.cli(&["push-notes", "--repo", fixture.repo.to_str().unwrap()]);
    assert!(push_output.status.success());
    assert!(String::from_utf8_lossy(&push_output.stdout).contains("warning:"));
    let install = fixture.cli(&["install-git", "--repo", fixture.repo.to_str().unwrap()]);
    assert!(install.status.success());
    let permissive = command("git")
        .args(["push", "origin", "HEAD:refs/heads/test"])
        .current_dir(&fixture.repo)
        .env("PROV_HOME", &fixture.store)
        .output()
        .unwrap();
    assert!(
        permissive.status.success(),
        "{}",
        String::from_utf8_lossy(&permissive.stderr)
    );
    assert_eq!(
        output(
            &fixture.root,
            &[
                "--git-dir",
                fixture.remote.to_str().unwrap(),
                "rev-parse",
                "refs/heads/test"
            ]
        ),
        first
    );

    git(&fixture.repo, &["config", "prov.strictNotesPush", "true"]);
    let second = fixture.make_note("second line");
    let strict = command("git")
        .args(["push", "origin", "HEAD:refs/heads/test"])
        .current_dir(&fixture.repo)
        .env("PROV_HOME", &fixture.store)
        .output()
        .unwrap();
    assert!(!strict.status.success());
    assert_eq!(
        output(
            &fixture.root,
            &[
                "--git-dir",
                fixture.remote.to_str().unwrap(),
                "rev-parse",
                "refs/heads/test"
            ]
        ),
        first
    );
    assert_ne!(first, second);
    fixture.drop_root();
}

#[test]
fn pre_push_install_is_idempotent_chains_existing_hook_and_uninstall_preserves_user_text() {
    let fixture = Fixture::new("pre-push-chain");
    let hooks = output(&fixture.repo, &["rev-parse", "--git-path", "hooks"]);
    let hook_path = fixture.repo.join(hooks).join("pre-push");
    fs::create_dir_all(hook_path.parent().unwrap()).unwrap();
    fs::write(
        &hook_path,
        "#!/bin/sh\necho user-hook-ran >> \"$HOOK_LOG\"\ncat > \"$HOOK_INPUT\"\nexit 0\n",
    )
    .unwrap();
    make_executable(&hook_path);
    let before = fixture.cli(&["enable", "--repo", fixture.repo.to_str().unwrap()]);
    assert!(before.status.success());
    let first = fs::read(&hook_path).unwrap();
    let second = fixture.cli(&["enable", "--repo", fixture.repo.to_str().unwrap()]);
    assert!(second.status.success());
    assert_eq!(fs::read(&hook_path).unwrap(), first);
    let text = String::from_utf8(first).unwrap();
    assert!(text.contains("push-notes"));
    assert!(text.contains("user-hook-ran"));
    let remove = fixture.cli(&["disable", "--repo", fixture.repo.to_str().unwrap()]);
    assert!(remove.status.success());
    let after = fs::read_to_string(&hook_path).unwrap();
    assert!(after.contains("user-hook-ran"));
    assert!(!after.contains("prov-hook >>>"));

    let hook_log = fixture.root.join("hook.log");
    let hook_input = fixture.root.join("hook-input.txt");
    let installed = fixture.cli(&["enable", "--repo", fixture.repo.to_str().unwrap()]);
    assert!(installed.status.success());
    let pushed = command("git")
        .args(["push", "origin", "HEAD:refs/heads/test"])
        .current_dir(&fixture.repo)
        .env("HOOK_LOG", &hook_log)
        .env("HOOK_INPUT", &hook_input)
        .env("PROV_HOME", &fixture.store)
        .output()
        .unwrap();
    assert!(
        pushed.status.success(),
        "{}",
        String::from_utf8_lossy(&pushed.stderr)
    );
    assert!(fs::read_to_string(hook_log)
        .unwrap()
        .contains("user-hook-ran"));
    assert!(fs::read_to_string(hook_input)
        .unwrap()
        .contains("refs/heads/test"));
    fixture.drop_root();
}
