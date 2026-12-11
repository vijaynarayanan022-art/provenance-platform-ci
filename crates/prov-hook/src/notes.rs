use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use std::time::{SystemTime, UNIX_EPOCH};

const NOTE_SCHEMA_VERSION: u64 = 1;
const OPERATION_CODES: &[&str] = &[
    "apply_patch",
    "PowerShell",
    "Bash",
    "run_in_terminal",
    "copilot_write",
    "copilot_edit",
    "create_file",
    "insert_edit_into_file",
    "replace_string_in_file",
    "multi_replace_string_in_file",
];
const EXCLUSION_CODES: &[&str] = &[
    "SENSITIVE_FILE",
    "GENERATED_BYTECODE",
    "DEPENDENCY_DIRECTORY",
    "BUILD_OUTPUT_DIRECTORY",
    "VENDORED_DIRECTORY",
    "LOCKFILE",
    "SOURCE_MAP",
    "MINIFIED_FILE",
    "BINARY_FILE",
    "BINARY_CONTENT",
    "GENERATED_HEADER",
    "FILE_SIZE_LIMIT",
];
const BASIS_CODES: &[&str] = &[
    "DIRECT_AGENT_PATCH",
    "DIRECT_ACCEPTED_EDIT",
    "EXACT_FRAGMENT_MATCH",
    "CONFLICTING_EVIDENCE",
    "HUMAN_EDIT_OF_PRIOR_AI_LINE",
    "X_DEGRADED",
    "X_DELAYED_COMMIT",
    "X_OVERLAPPING_SESSIONS",
    "X_RECONSTRUCTED_WINDOW",
    "X_TIME_CUT",
    "X_UNOBSERVED_EDIT",
    "X_UNOBSERVED_EDIT_IN_FILE",
];
const NOTE_KEYS: &[&str] = &[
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

struct NoteInput<'a> {
    repo: &'a std::path::Path,
    commit: &'a str,
    repo_id: &'a str,
    report_bytes: &'a [u8],
    line_bytes: &'a [u8],
    tools: &'a [String],
    replace: bool,
    note_is_missing: bool,
}

pub fn command(args: impl Iterator<Item = String>) -> Result<String, String> {
    let mut repo = std::env::current_dir().map_err(|error| error.to_string())?;
    let mut revision = "HEAD".to_owned();
    let mut replace = false;
    let mut args = args;
    while let Some(argument) = args.next() {
        match argument.as_str() {
            "--repo" => repo = PathBuf::from(args.next().ok_or("--repo needs a path")?),
            "--commit" => revision = args.next().ok_or("--commit needs a revision")?,
            "--replace" => replace = true,
            _ => return Err(format!("unknown note argument: {argument}")),
        }
    }

    write_for_revision(&repo, &revision, replace)
}

pub fn push_command(args: impl Iterator<Item = String>) -> Result<String, String> {
    let mut repo = std::env::current_dir().unwrap_or_default();
    let mut remote = "origin".to_owned();
    let mut dry_run = false;
    let mut input_file = None;
    let result = (|| {
        let mut args = args;
        while let Some(argument) = args.next() {
            match argument.as_str() {
                "--repo" => repo = PathBuf::from(args.next().ok_or("--repo needs a path")?),
                "--remote" => remote = args.next().ok_or("--remote needs a name")?,
                "--dry-run" => dry_run = true,
                "--input-file" => {
                    input_file = Some(PathBuf::from(
                        args.next().ok_or("--input-file needs a path")?,
                    ))
                }
                _ => return Err(format!("unknown push-notes argument: {argument}")),
            }
        }
        let root = git(&repo, &["rev-parse", "--show-toplevel"])?;
        let root = PathBuf::from(root.trim());
        if let Some(path) = input_file {
            if let Ok(input) = std::fs::read(path) {
                let _ = std::panic::catch_unwind(|| prepare_pushed_commits(&root, &input));
            }
        }
        push_ref(&root, &remote, dry_run)
    })();
    match result {
        Ok(output) => Ok(output),
        Err(error) if strict_push_enabled(&repo) => Err(error),
        Err(error) => Ok(format!(
            "warning: {}",
            error.lines().next().unwrap_or("notes push failed")
        )),
    }
}

fn strict_push_enabled(repo: &std::path::Path) -> bool {
    git(repo, &["config", "--bool", "--get", "prov.strictNotesPush"])
        .is_ok_and(|value| value.trim() == "true")
}

fn prepare_pushed_commits(repo: &std::path::Path, input: &[u8]) {
    let timeout_ms = git(
        repo,
        &["config", "--int", "--get", "prov.notesPrepareTimeoutMs"],
    )
    .ok()
    .and_then(|value| value.trim().parse::<u64>().ok())
    .unwrap_or(5000)
    .clamp(100, 10000);
    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    let zero = |value: &str| value.bytes().all(|byte| byte == b'0');
    let mut seen = BTreeSet::new();
    let mut candidates = Vec::new();
    for line in input.split(|byte| *byte == b'\n') {
        let Ok(line) = std::str::from_utf8(line) else {
            continue;
        };
        let mut fields = line.split_whitespace();
        let (Some(_local_ref), Some(local_sha), Some(_remote_ref), Some(remote_sha)) =
            (fields.next(), fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        if zero(local_sha) || !is_hex_id(local_sha) {
            continue;
        }
        let mut args = vec!["rev-list".to_owned(), local_sha.to_owned()];
        if !zero(remote_sha) && is_hex_id(remote_sha) {
            args.push(format!("^{remote_sha}"));
        }
        let refs: Vec<_> = args.iter().map(String::as_str).collect();
        if let Ok(output) = git(repo, &refs) {
            for commit in output.lines() {
                if seen.insert(commit.to_owned()) {
                    candidates.push(commit.to_owned());
                }
            }
        }
    }

    let reports = prov_capture::commit::reports_for_commits(repo, &candidates).ok();
    let noted_commits: BTreeSet<_> = git(repo, &["notes", "--ref=prov", "list"])
        .unwrap_or_default()
        .lines()
        .filter_map(|line| line.split_once(' ').map(|(_, commit)| commit.to_owned()))
        .collect();
    let mut missing_reports = Vec::new();
    let mut phase_one = Vec::new();
    for (index, commit) in candidates.iter().enumerate() {
        if noted_commits.contains(commit) {
            continue;
        }
        if reports
            .as_ref()
            .and_then(|reports| reports.reports.get(index))
            .is_some_and(Option::is_some)
        {
            phase_one.push(index);
        } else {
            missing_reports.push(commit.clone());
        }
    }

    let phase_one_commits: Vec<_> = phase_one
        .iter()
        .map(|index| candidates[*index].clone())
        .collect();
    if let Some(reports) = reports.as_ref().filter(|_| !phase_one_commits.is_empty()) {
        if let (Ok(lines), Ok(tools)) = (
            prov_capture::commit::lines_for_commits(repo, &phase_one_commits),
            prov_capture::commit::tools_for_commits(repo, &phase_one_commits),
        ) {
            for (phase_index, candidate_index) in phase_one.iter().enumerate() {
                if Instant::now() >= deadline {
                    break;
                }
                let (Some(report), Some(line_bytes), Some(tool_names)) = (
                    reports.reports[*candidate_index].as_deref(),
                    lines[phase_index].as_deref(),
                    tools.get(phase_index),
                ) else {
                    continue;
                };
                let _ = write_note_from_artifacts(NoteInput {
                    repo,
                    commit: &candidates[*candidate_index],
                    repo_id: &reports.repo_id,
                    report_bytes: report,
                    line_bytes,
                    tools: tool_names,
                    replace: false,
                    note_is_missing: true,
                });
            }
        }
    }

    for commit in missing_reports.into_iter().rev() {
        if Instant::now() >= deadline {
            break;
        }
        if git_result(repo, &["notes", "--ref=prov", "show", &commit]).is_ok() {
            continue;
        }
        let Ok(mut child) = Command::new(std::env::current_exe().unwrap_or_default())
            .args(["derive", "--repo"])
            .arg(repo)
            .args(["--commit", &commit])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        else {
            continue;
        };
        loop {
            match child.try_wait() {
                Ok(Some(status)) => {
                    if status.success() && Instant::now() < deadline {
                        let _ = write_for_revision(repo, &commit, false);
                    }
                    break;
                }
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(10))
                }
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return;
                }
            }
        }
    }
}

pub fn fetch_command(args: impl Iterator<Item = String>) -> Result<String, String> {
    let mut repo = std::env::current_dir().map_err(|error| error.to_string())?;
    let mut remote = "origin".to_owned();
    let mut args = args;
    while let Some(argument) = args.next() {
        match argument.as_str() {
            "--repo" => repo = PathBuf::from(args.next().ok_or("--repo needs a path")?),
            "--remote" => remote = args.next().ok_or("--remote needs a name")?,
            _ => return Err(format!("unknown fetch-notes argument: {argument}")),
        }
    }
    let root = git(&repo, &["rev-parse", "--show-toplevel"])?;
    fetch_ref(&PathBuf::from(root.trim()), &remote)
}

pub fn fetch_ref(repo: &std::path::Path, remote: &str) -> Result<String, String> {
    if remote.is_empty() || remote.starts_with('-') {
        return Err("--remote must be a remote name, not an option".into());
    }
    merge_remote_notes(repo, remote)?;
    Ok(format!("fetched refs/notes/prov from remote {remote}"))
}

pub fn push_ref(repo: &std::path::Path, remote: &str, dry_run: bool) -> Result<String, String> {
    if remote.is_empty() || remote.starts_with('-') {
        return Err("--remote must be a remote name, not an option".into());
    }
    merge_remote_notes(repo, remote)?;
    if git(
        repo,
        &["rev-parse", "--verify", "--quiet", "refs/notes/prov"],
    )
    .is_err()
    {
        return Ok("no local refs/notes/prov to push".into());
    }

    let mut command = Command::new("git");
    command
        .arg("-C")
        .arg(repo)
        .arg("push")
        .arg("--no-verify")
        .arg("--porcelain");
    if dry_run {
        command.arg("--dry-run");
    }
    let output = command
        .arg(remote)
        .arg("refs/notes/prov:refs/notes/prov")
        .output()
        .map_err(|error| format!("could not run git push: {error}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        let stdout = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        let detail = if stderr.is_empty() { stdout } else { stderr };
        let detail = detail
            .lines()
            .next()
            .unwrap_or("remote rejected the update");
        return Err(format!(
            "could not push refs/notes/prov to {remote}: {detail}. No force push was attempted."
        ));
    }
    if dry_run {
        Ok(format!(
            "dry run succeeded for refs/notes/prov to remote {remote}; no data was pushed"
        ))
    } else {
        Ok(format!("pushed refs/notes/prov to remote {remote}"))
    }
}

fn merge_remote_notes(repo: &std::path::Path, remote: &str) -> Result<(), String> {
    let listing = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["ls-remote", remote, "refs/notes/prov"])
        .output()
        .map_err(|error| format!("could not inspect remote notes: {error}"))?;
    if !listing.status.success() {
        return Err(format!(
            "could not inspect refs/notes/prov on {remote}: {}",
            String::from_utf8_lossy(&listing.stderr).trim()
        ));
    }
    if listing.stdout.is_empty() {
        return Ok(());
    }
    let temp_ref = format!("refs/notes/prov-remote-{}", std::process::id());
    let refspec = format!("+refs/notes/prov:{temp_ref}");
    let fetch = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["fetch", "--no-tags", remote, &refspec])
        .output()
        .map_err(|error| format!("could not fetch remote notes: {error}"))?;
    if !fetch.status.success() {
        return Err(format!(
            "could not fetch refs/notes/prov from {remote}: {}",
            String::from_utf8_lossy(&fetch.stderr).trim()
        ));
    }
    let result = merge_fetched_notes(repo, &temp_ref);
    let _ = git(repo, &["update-ref", "-d", &temp_ref]);
    result
}

fn merge_fetched_notes(repo: &std::path::Path, remote_ref: &str) -> Result<(), String> {
    let listed = git(repo, &["notes", &format!("--ref={remote_ref}"), "list"])?;
    for line in listed.lines() {
        let Some((_note_object, commit)) = line.split_once(' ') else {
            continue;
        };
        let remote_bytes = git_result(
            repo,
            &["notes", &format!("--ref={remote_ref}"), "show", commit],
        )?;
        let remote_value = normalize_note(commit, &remote_bytes)?;
        let local_bytes = git_result(repo, &["notes", "--ref=prov", "show", commit]);
        let local_value = match local_bytes {
            Ok(bytes) => Some(normalize_note(commit, &bytes)?),
            Err(_) => None,
        };
        let selected = local_value.as_ref().map_or_else(
            || remote_value.clone(),
            |local| {
                if note_order(local) >= note_order(&remote_value) {
                    local.clone()
                } else {
                    remote_value.clone()
                }
            },
        );
        if local_value.as_ref() == Some(&selected) {
            continue;
        }
        let mut bytes = serde_json::to_vec_pretty(&selected).map_err(|error| error.to_string())?;
        bytes.push(b'\n');
        let mut child = Command::new("git")
            .arg("-C")
            .arg(repo)
            .args([
                "-c",
                "user.name=prov-hook",
                "-c",
                "user.email=prov-hook@invalid",
            ])
            .args(["notes", "--ref=prov", "add", "--force", "-F", "-", commit])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|error| format!("could not merge note for {commit}: {error}"))?;
        child
            .stdin
            .take()
            .ok_or("could not open note input")?
            .write_all(&bytes)
            .map_err(|error| format!("could not write merged note: {error}"))?;
        let output = child
            .wait_with_output()
            .map_err(|error| error.to_string())?;
        if !output.status.success() {
            return Err(format!(
                "could not merge note for {commit}: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
    }
    let output = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args([
            "-c",
            "user.name=prov-hook",
            "-c",
            "user.email=prov-hook@invalid",
        ])
        .args([
            "notes",
            "--ref=prov",
            "merge",
            "--strategy=ours",
            remote_ref,
        ])
        .output()
        .map_err(|error| format!("could not merge remote notes: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "could not merge remote notes: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(())
}

fn normalize_note(commit: &str, bytes: &[u8]) -> Result<Value, String> {
    let value: Value = serde_json::from_slice(bytes)
        .map_err(|error| format!("invalid note for {commit}: {error}"))?;
    if value["schemaVersion"] == NOTE_SCHEMA_VERSION {
        validate_note_keys(&value)?;
        return Ok(value);
    }
    if value["schema"] == "prov.commit-note/0.1" {
        let report = value.get("report").ok_or("legacy note has no report")?;
        let lines = value.get("lines").ok_or("legacy note has no sidecar")?;
        let tools = value["tools"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect::<Vec<_>>();
        let repo_id = value["repo_id"]
            .as_str()
            .ok_or("legacy note has no repository ID")?;
        if report["commit"].as_str() != Some(commit) || lines["commit"].as_str() != Some(commit) {
            return Err(format!("legacy note commit mismatch for {commit}"));
        }
        let mut projected = project_note(repo_id, commit, report, lines, &tools)?;
        projected["derivedAt"] = json!(0);
        return Ok(projected);
    }
    Err(format!("unsupported note schema for {commit}"))
}

fn validate_note_keys(value: &Value) -> Result<(), String> {
    match value {
        Value::Object(object) => {
            for (key, child) in object {
                if !NOTE_KEYS.contains(&key.as_str()) {
                    return Err(format!("note contains non-allowlisted key {key}"));
                }
                validate_note_keys(child)?;
            }
        }
        Value::Array(items) => {
            for item in items {
                validate_note_keys(item)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn note_order(note: &Value) -> (u128, String) {
    let derived_at = note["derivedAt"]
        .as_u64()
        .map(u128::from)
        .or_else(|| {
            note["derivedAt"]
                .as_str()
                .and_then(|value| value.parse().ok())
        })
        .unwrap_or_default();
    (derived_at, serde_json::to_string(note).unwrap_or_default())
}

pub fn write_for_revision(
    repo_path: &std::path::Path,
    revision: &str,
    replace: bool,
) -> Result<String, String> {
    let root = git(repo_path, &["rev-parse", "--show-toplevel"])?;
    let root = PathBuf::from(root.trim());
    let revision = format!("{revision}^{{commit}}");
    let commit = git(
        &root,
        &["rev-parse", "--verify", "--end-of-options", &revision],
    )?;
    let commit = commit.trim().to_owned();

    let commits = vec![commit.clone()];
    let reports = prov_capture::commit::reports_for_commits(&root, &commits)?;
    let repo_id = reports.repo_id.clone();
    let report_bytes = reports.reports.into_iter().next().flatten().ok_or_else(|| {
        format!("no derived report for {commit}; run `prov-hook derive --repo <path> --commit {commit}` first")
    })?;
    let line_bytes = prov_capture::commit::lines_for_commits(&root, &commits)?
        .into_iter()
        .next()
        .flatten()
        .ok_or_else(|| format!("no line sidecar for {commit}; derive the commit again first"))?;
    let tools = prov_capture::commit::tools_for_commits(&root, &commits)?
        .into_iter()
        .next()
        .unwrap_or_default();

    write_note_from_artifacts(NoteInput {
        repo: &root,
        commit: &commit,
        repo_id: &repo_id,
        report_bytes: &report_bytes,
        line_bytes: &line_bytes,
        tools: &tools,
        replace,
        note_is_missing: false,
    })
}

fn write_note_from_artifacts(input: NoteInput<'_>) -> Result<String, String> {
    let NoteInput {
        repo,
        commit,
        repo_id,
        report_bytes,
        line_bytes,
        tools,
        mut replace,
        note_is_missing,
    } = input;
    let report: Value = serde_json::from_slice(report_bytes)
        .map_err(|error| format!("stored commit report is invalid JSON: {error}"))?;
    let lines: Value = serde_json::from_slice(line_bytes)
        .map_err(|error| format!("stored line sidecar is invalid JSON: {error}"))?;
    validate_artifact(&report, "prov.commit/0.1", commit, "commit report")?;
    validate_artifact(&lines, "prov.lines/0.1", commit, "line sidecar")?;

    let note = project_note(repo_id, commit, &report, &lines, tools)?;
    let mut note_bytes = serde_json::to_vec_pretty(&note)
        .map_err(|error| format!("could not serialize commit note: {error}"))?;
    note_bytes.push(b'\n');

    if !note_is_missing {
        match git_result(repo, &["notes", "--ref=prov", "show", commit]) {
            Ok(existing) => {
                let existing_value: Value = serde_json::from_slice(&existing)
                .map_err(|error| {
                    format!(
                        "existing refs/notes/prov note is not valid JSON: {error}; use --replace to overwrite it"
                    )
                })?;
                if existing_value == note {
                    return Ok(format!(
                        "commit note already up to date for {commit} (refs/notes/prov)"
                    ));
                }
                if existing_value["schemaVersion"] == NOTE_SCHEMA_VERSION {
                    let mut comparable = existing_value.clone();
                    comparable["derivedAt"] = note["derivedAt"].clone();
                    if comparable == note {
                        return Ok(format!(
                            "commit note already up to date for {commit} (refs/notes/prov)"
                        ));
                    }
                }
                let known_legacy_note = existing_value["schema"] == "prov.commit-note/0.1";
                let older_algorithm_note = existing_value["schemaVersion"] == NOTE_SCHEMA_VERSION
                    && existing_value["commit"] == commit
                    && existing_value["repoId"] == repo_id
                    && validate_note_keys(&existing_value).is_ok()
                    && existing_value["algorithmVersion"]
                        .as_str()
                        .zip(note["algorithmVersion"].as_str())
                        .is_some_and(|(existing, current)| is_older_version(existing, current));
                if !replace && !known_legacy_note && !older_algorithm_note {
                    return Err(format!(
                    "a different refs/notes/prov note already exists for {commit}; review it, then pass --replace to overwrite"
                ));
                }
                if known_legacy_note || older_algorithm_note {
                    replace = true;
                }
            }
            Err(error) if error.contains("no note found for object") => {}
            Err(error) => return Err(format!("could not inspect refs/notes/prov: {error}")),
        }
    }

    let mut child = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args([
            "-c",
            "user.name=prov-hook",
            "-c",
            "user.email=prov-hook@invalid",
        ])
        .args(["notes", "--ref=prov", "add"])
        .args(if replace { vec!["--force"] } else { Vec::new() })
        .args(["-F", "-", commit])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| format!("could not start git notes: {error}"))?;
    child
        .stdin
        .take()
        .ok_or("could not open git notes input")?
        .write_all(&note_bytes)
        .map_err(|error| format!("could not write commit note: {error}"))?;
    let output = child
        .wait_with_output()
        .map_err(|error| format!("could not finish git notes: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "git notes failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(format!(
        "wrote commit note for {commit} to refs/notes/prov (local only; not pushed)"
    ))
}

fn project_note(
    repo_id: &str,
    commit: &str,
    report: &Value,
    lines: &Value,
    tools: &[String],
) -> Result<Value, String> {
    if !is_hex_id(repo_id) || !is_hex_id(commit) {
        return Err("repository or commit identity is malformed".into());
    }
    let totals = report.get("totals").ok_or("commit report has no totals")?;
    let counts = project_counts(totals);
    let file_counts = report["files"]
        .as_array()
        .ok_or("commit report has no files")?;
    let mut ranges_by_file = BTreeMap::<String, Vec<Value>>::new();
    let mut tool_names = BTreeSet::<(String, String)>::new();
    if let Some(attributions) = lines["attributions"].as_array() {
        for range in attributions {
            let path =
                safe_relative_path(range["path"].as_str().ok_or("attribution has no path")?)?;
            if let Some(source) = range.get("source") {
                if let (Some(adapter), Some(tool)) = (
                    safe_tool_name(source["adapterId"].as_str()),
                    safe_tool_name(source["toolId"].as_str()),
                ) {
                    tool_names.insert((adapter, tool));
                }
            }
            ranges_by_file
                .entry(path)
                .or_default()
                .push(project_range(range)?);
        }
    }
    for tool in tools {
        if let Some(tool) = safe_tool_name(Some(tool)) {
            tool_names.insert((tool.clone(), tool));
        }
    }

    let mut files = Vec::with_capacity(file_counts.len());
    for file in file_counts {
        let path = safe_relative_path(file["path"].as_str().ok_or("file report has no path")?)?;
        files.push(json!({
            "path": path,
            "counts": project_counts(file),
            "ranges": ranges_by_file.remove(&path).unwrap_or_default(),
        }));
    }
    if !ranges_by_file.is_empty() {
        return Err("line attribution refers to a file missing from the commit report".into());
    }
    let algorithm_version = "deterministic-v1";
    let line_survival_version = prov_capture::commit::LINE_SURVIVAL_VERSION;

    let coverage = report["coverage"]
        .as_str()
        .filter(|value| ["high", "medium", "low", "none"].contains(value))
        .ok_or("commit report has an unknown coverage band")?;
    let note = json!({
        "schemaVersion": NOTE_SCHEMA_VERSION,
        "repoId": repo_id,
        "commit": commit,
        "algorithmVersion": algorithm_version,
        "lineSurvivalVersion": line_survival_version,
        "derivedAt": SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos(),
        "tools": tool_names.into_iter().map(|(adapter_id, tool_id)| json!({"adapterId": adapter_id, "toolId": tool_id})).collect::<Vec<_>>(),
        "counts": counts,
        "coverageBand": coverage,
        "files": files,
    });
    validate_note_keys(&note)?;
    Ok(note)
}

fn project_counts(source: &Value) -> Value {
    let eligible = source["e"].as_u64().unwrap_or_default();
    let ai_direct = source["ai_direct"].as_u64().unwrap_or_default();
    let ai_strong = source["ai_strong"].as_u64().unwrap_or_default();
    let ai_probable = source["ai_probable"].as_u64().unwrap_or_default();
    let mixed = source["mixed"].as_u64().unwrap_or_default();
    let integer = |key: &str| source[key].as_u64().map(Value::from).unwrap_or(Value::Null);
    let pct = |numerator| percentage_tenths(numerator, eligible);
    json!({
        "eligible": integer("e"),
        "ai_direct": integer("ai_direct"),
        "ai_strong": integer("ai_strong"),
        "ai_probable": integer("ai_probable"),
        "mixed": integer("mixed"),
        "unknown": integer("unknown"),
        "excluded": integer("excluded"),
        "deterministicPct": pct(ai_direct.saturating_add(ai_strong)),
        "linkedPct": pct(ai_direct.saturating_add(ai_strong).saturating_add(ai_probable).saturating_add(mixed)),
    })
}

fn percentage_tenths(numerator: u64, denominator: u64) -> Value {
    if denominator == 0 {
        return Value::Null;
    }
    let tenths =
        (u128::from(numerator) * 1000 + u128::from(denominator) / 2) / u128::from(denominator);
    Value::from(tenths as f64 / 10.0)
}

fn is_older_version(existing: &str, current: &str) -> bool {
    let Some((existing_name, existing_version)) = existing.rsplit_once("-v") else {
        return false;
    };
    let Some((current_name, current_version)) = current.rsplit_once("-v") else {
        return false;
    };
    existing_name == current_name
        && existing_version
            .parse::<u64>()
            .ok()
            .zip(current_version.parse::<u64>().ok())
            .is_some_and(|(existing, current)| existing < current)
}

fn project_range(source: &Value) -> Result<Value, String> {
    let operation = source["operation"]
        .as_str()
        .filter(|value| OPERATION_CODES.contains(value));
    let exclusion_reason = source["exclusionReason"]
        .as_str()
        .filter(|value| EXCLUSION_CODES.contains(value));
    let mut value = Map::new();
    for key in ["startLine", "endLine", "endLineExclusive"] {
        if let Some(field) = source.get(key).filter(|value| value.as_u64().is_some()) {
            value.insert(key.to_owned(), field.clone());
        }
    }
    if let Some(category) = source["category"].as_str().filter(|value| {
        [
            "ai_direct",
            "ai_strong",
            "ai_probable",
            "mixed",
            "unknown",
            "excluded",
        ]
        .contains(value)
    }) {
        value.insert("category".into(), Value::String(category.to_owned()));
    }
    if let Some(score) = source
        .get("score")
        .filter(|value| value.is_null() || value.as_f64().is_some())
    {
        value.insert("score".into(), score.clone());
    }
    if let Some(band) = source["confidenceBand"]
        .as_str()
        .filter(|value| ["high", "medium", "low", "none"].contains(value))
    {
        value.insert("confidenceBand".into(), Value::String(band.to_owned()));
    }
    if let Some(basis) = source["primaryBasis"]
        .as_str()
        .filter(|value| BASIS_CODES.contains(value))
    {
        value.insert("primaryBasis".into(), Value::String(basis.to_owned()));
    }
    for key in ["supportingBasis", "limitingBasis"] {
        let values = source[key]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .filter(|value| BASIS_CODES.contains(value))
            .map(|value| Value::String(value.to_owned()))
            .collect::<Vec<_>>();
        value.insert(key.into(), json!(values));
    }
    if let Some(operation) = operation {
        value.insert("operation".into(), Value::String(operation.to_owned()));
    }
    if let Some(reason) = exclusion_reason {
        value.insert("exclusionReason".into(), Value::String(reason.to_owned()));
    }
    if source["algorithmProfile"] == "deterministic-v1" {
        value.insert("algorithmProfile".into(), json!("deterministic-v1"));
    }
    if source["scoreProfile"] == "score-v1" {
        value.insert("scoreProfile".into(), json!("score-v1"));
    }
    if source["exclusionClassifier"] == "exclusion-v1" {
        value.insert("exclusionClassifier".into(), json!("exclusion-v1"));
    }
    if let Some(origin) = source.get("priorAiOrigin") {
        let mut projected = Map::new();
        if let Some(commit) = origin["originCommit"]
            .as_str()
            .filter(|value| is_hex_id(value))
        {
            projected.insert("originCommit".into(), json!(commit));
        }
        if let Some(line) = origin["originLine"].as_u64() {
            projected.insert("originLine".into(), json!(line));
        }
        if let Some(overlap) = origin["overlap"].as_f64() {
            projected.insert("overlap".into(), json!(overlap));
        }
        value.insert("priorAiOrigin".into(), Value::Object(projected));
    }
    if !value.contains_key("startLine") || !value.contains_key("endLine") {
        return Err("attribution range lacks line bounds".into());
    }
    Ok(Value::Object(value))
}

fn safe_relative_path(path: &str) -> Result<String, String> {
    let normalized = path.replace('\\', "/");
    let drive_path = normalized.as_bytes().get(1) == Some(&b':');
    if normalized.is_empty()
        || normalized.starts_with('/')
        || drive_path
        || normalized.split('/').any(|part| part == "..")
    {
        return Err("note projection rejected a non-relative file path".into());
    }
    Ok(normalized)
}

fn safe_tool_name(value: Option<&str>) -> Option<String> {
    let value = value?;
    matches!(value, "codex" | "vscode-copilot").then(|| value.to_owned())
}

fn is_hex_id(value: &str) -> bool {
    matches!(value.len(), 40 | 64) && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn validate_artifact(value: &Value, schema: &str, commit: &str, label: &str) -> Result<(), String> {
    if value.get("schema").and_then(Value::as_str) != Some(schema) {
        return Err(format!(
            "{label} has an unsupported schema; expected {schema}"
        ));
    }
    if value.get("commit").and_then(Value::as_str) != Some(commit) {
        return Err(format!(
            "{label} belongs to a different commit; derive it again first"
        ));
    }
    Ok(())
}

fn git(repo: &std::path::Path, args: &[&str]) -> Result<String, String> {
    let output = git_result(repo, args)?;
    String::from_utf8(output).map_err(|error| format!("git returned non-UTF-8 output: {error}"))
}

fn git_result(repo: &std::path::Path, args: &[&str]) -> Result<Vec<u8>, String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .output()
        .map_err(|error| format!("could not run git: {error}"))?;
    if output.status.success() {
        Ok(output.stdout)
    } else {
        Err(String::from_utf8_lossy(&output.stderr).trim().to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::note_order;
    use serde_json::json;

    #[test]
    fn note_merge_ties_use_canonical_json_order() {
        let first = json!({"derivedAt": 42, "operation": "Bash"});
        let second = json!({"derivedAt": 42, "operation": "PowerShell"});

        assert!(note_order(&second) > note_order(&first));
    }
}
