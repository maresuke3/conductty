use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use egui::{Color32, FontId, RichText, Stroke, Vec2};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ReviewStatus {
    #[default]
    Open,
    AiWorking,
    Lgtm,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReviewMessage {
    pub author: String,
    pub body: String,
    pub timestamp: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReviewThread {
    pub id: String,
    pub file: String,
    pub line: Option<usize>,
    pub side: String,
    pub resolved: bool,
    pub submitted: bool,
    pub messages: Vec<ReviewMessage>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ReviewState {
    pub repo_root: String,
    pub status: ReviewStatus,
    pub threads: Vec<ReviewThread>,
    #[serde(default)]
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffLineKind {
    HunkHeader,
    Context,
    Add,
    Delete,
}

#[derive(Debug, Clone)]
pub struct DiffLine {
    pub kind: DiffLineKind,
    pub old_line: Option<usize>,
    pub new_line: Option<usize>,
    pub text: String,
}

#[derive(Debug, Clone)]
pub struct DiffFile {
    pub path: String,
    pub status: String,
    pub additions: usize,
    pub deletions: usize,
    pub lines: Vec<DiffLine>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DiffScope {
    #[default]
    WorkingTree,
    LastCommit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DiffViewMode {
    Unified,
    #[default]
    Split,
}

#[derive(Debug, Clone)]
pub struct ReviewSnapshot {
    pub repo_root: Option<PathBuf>,
    pub branch: String,
    pub scope: DiffScope,
    pub review_file: Option<PathBuf>,
    pub files: Vec<DiffFile>,
    pub state: ReviewState,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReviewUiAction {
    None,
    CompleteReview,
    Refresh,
    ToggleScope,
    SubmitToAi,
    Lgtm,
    ClearAll,
    SaveState,
}

pub struct ReviewModalState {
    pub open: bool,
    pub loading: bool,
    pub scope: DiffScope,
    pub view_mode: DiffViewMode,
    pub repo_root: Option<PathBuf>,
    pub branch: String,
    pub review_file: Option<PathBuf>,
    pub files: Vec<DiffFile>,
    pub selected_file: String,
    pub state: ReviewState,
    pub error: Option<String>,
    pub draft_target: Option<(String, Option<usize>, String)>,
    pub draft_buf: String,
    pub reply_bufs: HashMap<String, String>,
    pub collapsed_files: HashMap<String, bool>,
    pub scroll_to_file: Option<String>,
    pub cursor_idx: usize,
    pub cursor_target: Option<(String, Option<usize>, String)>,
    pub scroll_to_cursor: bool,
    pub focus_draft_next_frame: bool,
    pub total_nav_rows: usize,
    pub last_poll: Instant,
    pub last_file_mtime: Option<SystemTime>,
}

impl Default for ReviewModalState {
    fn default() -> Self {
        Self {
            open: false,
            loading: false,
            scope: DiffScope::WorkingTree,
            view_mode: DiffViewMode::Split,
            repo_root: None,
            branch: String::new(),
            review_file: None,
            files: Vec::new(),
            selected_file: String::new(),
            state: ReviewState::default(),
            error: None,
            draft_target: None,
            draft_buf: String::new(),
            reply_bufs: HashMap::new(),
            collapsed_files: HashMap::new(),
            scroll_to_file: None,
            cursor_idx: 0,
            cursor_target: None,
            scroll_to_cursor: false,
            focus_draft_next_frame: false,
            total_nav_rows: 0,
            last_poll: Instant::now(),
            last_file_mtime: None,
        }
    }
}

pub fn now_timestamp() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    format!("{secs}")
}

fn review_file_for_repo(repo_root: &Path) -> PathBuf {
    let git_dir = repo_root.join(".git");
    if git_dir.is_dir() {
        return git_dir.join("conductty-review.json");
    }
    let mut hash: u64 = 0xcbf29ce484222325;
    for b in repo_root.to_string_lossy().as_bytes() {
        hash ^= u64::from(*b);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    let base = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join(".local/share/conductty/reviews");
    base.join(format!("{hash:016x}.json"))
}

pub fn load_review_state(review_file: &Path, repo_root: &Path) -> ReviewState {
    if let Ok(raw) = fs::read_to_string(review_file)
        && let Ok(mut st) = serde_json::from_str::<ReviewState>(&raw)
    {
        if st.repo_root.is_empty() {
            st.repo_root = repo_root.to_string_lossy().into_owned();
        }
        return st;
    }
    ReviewState {
        repo_root: repo_root.to_string_lossy().into_owned(),
        status: ReviewStatus::Open,
        threads: Vec::new(),
        last_error: None,
    }
}

pub fn save_review_state(review_file: &Path, state: &ReviewState) -> Result<(), String> {
    if let Some(parent) = review_file.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("create {}: {e}", parent.display()))?;
    }
    let json = serde_json::to_string_pretty(state).map_err(|e| e.to_string())?;
    let tmp = review_file.with_extension("json.tmp");
    fs::write(&tmp, json).map_err(|e| format!("write {}: {e}", tmp.display()))?;
    fs::rename(&tmp, review_file).map_err(|e| format!("rename {}: {e}", review_file.display()))
}

/// Untrusted repos can set `core.fsmonitor` to an arbitrary command; never let git run it.
fn git_command(cwd: &Path, args: &[&str]) -> Command {
    let mut cmd = Command::new("git");
    cmd.args(["-c", "core.fsmonitor=false", "-C"])
        .arg(cwd)
        .args(args);
    cmd
}

fn run_git(cwd: &Path, args: &[&str]) -> Result<String, String> {
    let out = git_command(cwd, args)
        .output()
        .map_err(|e| format!("failed to run git: {e}"))?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

pub fn parse_unified_diff(diff_text: &str, statuses: &HashMap<String, String>) -> Vec<DiffFile> {
    let mut files: Vec<DiffFile> = Vec::new();
    let mut cur: Option<DiffFile> = None;
    let mut old_ln: usize = 0;
    let mut new_ln: usize = 0;

    for raw_line in diff_text.lines() {
        if let Some(rest) = raw_line.strip_prefix("diff --git ") {
            if let Some(f) = cur.take() {
                files.push(f);
            }
            let path = rest.split(" b/").nth(1).unwrap_or(rest).trim().to_string();
            let status = statuses
                .get(&path)
                .cloned()
                .unwrap_or_else(|| "M".to_string());
            cur = Some(DiffFile {
                path,
                status,
                additions: 0,
                deletions: 0,
                lines: Vec::new(),
            });
            continue;
        }
        let Some(file) = cur.as_mut() else {
            continue;
        };
        if raw_line.starts_with("index ")
            || raw_line.starts_with("--- ")
            || raw_line.starts_with("+++ ")
            || raw_line.starts_with("new file mode")
            || raw_line.starts_with("deleted file mode")
            || raw_line.starts_with("similarity index")
            || raw_line.starts_with("rename from")
            || raw_line.starts_with("rename to")
        {
            continue;
        }
        if raw_line.starts_with("@@ ") {
            if let Some((o, n)) = parse_hunk_start(raw_line) {
                old_ln = o;
                new_ln = n;
            }
            file.lines.push(DiffLine {
                kind: DiffLineKind::HunkHeader,
                old_line: None,
                new_line: None,
                text: raw_line.to_string(),
            });
            continue;
        }
        if let Some(added) = raw_line.strip_prefix('+') {
            file.additions += 1;
            file.lines.push(DiffLine {
                kind: DiffLineKind::Add,
                old_line: None,
                new_line: Some(new_ln),
                text: added.to_string(),
            });
            new_ln += 1;
        } else if let Some(deleted) = raw_line.strip_prefix('-') {
            file.deletions += 1;
            file.lines.push(DiffLine {
                kind: DiffLineKind::Delete,
                old_line: Some(old_ln),
                new_line: None,
                text: deleted.to_string(),
            });
            old_ln += 1;
        } else if let Some(ctx) = raw_line.strip_prefix(' ') {
            file.lines.push(DiffLine {
                kind: DiffLineKind::Context,
                old_line: Some(old_ln),
                new_line: Some(new_ln),
                text: ctx.to_string(),
            });
            old_ln += 1;
            new_ln += 1;
        }
    }
    if let Some(f) = cur.take() {
        files.push(f);
    }
    files
}

fn parse_hunk_start(header: &str) -> Option<(usize, usize)> {
    // @@ -12,7 +14,9 @@ ...
    let inner = header.strip_prefix("@@ ")?.split(" @@").next()?;
    let mut parts = inner.split_whitespace();
    let old_part = parts.next()?.strip_prefix('-')?;
    let new_part = parts.next()?.strip_prefix('+')?;
    let old_start = old_part.split(',').next()?.parse().ok()?;
    let new_start = new_part.split(',').next()?.parse().ok()?;
    Some((old_start, new_start))
}

pub fn load_review_snapshot(cwd: &Path, requested_scope: DiffScope) -> ReviewSnapshot {
    let top = match run_git(cwd, &["rev-parse", "--show-toplevel"]) {
        Ok(s) => PathBuf::from(s.trim()),
        Err(err) => {
            return ReviewSnapshot {
                repo_root: None,
                branch: String::new(),
                scope: requested_scope,
                review_file: None,
                files: Vec::new(),
                state: ReviewState::default(),
                error: Some(format!("Not a git repository ({}): {err}", cwd.display())),
            };
        }
    };
    let branch = run_git(&top, &["branch", "--show-current"])
        .unwrap_or_default()
        .trim()
        .to_string();

    let mut scope = requested_scope;
    let mut files = match scope {
        DiffScope::WorkingTree => load_working_tree_diff(&top),
        DiffScope::LastCommit => load_last_commit_diff(&top),
    };
    if scope == DiffScope::WorkingTree && files.is_empty() {
        let last_commit_files = load_last_commit_diff(&top);
        if !last_commit_files.is_empty() {
            scope = DiffScope::LastCommit;
            files = last_commit_files;
        }
    }

    let review_file = review_file_for_repo(&top);
    let state = load_review_state(&review_file, &top);
    ReviewSnapshot {
        repo_root: Some(top),
        branch,
        scope,
        review_file: Some(review_file),
        files,
        state,
        error: None,
    }
}

fn load_last_commit_diff(top: &Path) -> Vec<DiffFile> {
    let diff_text = run_git(
        top,
        &[
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--src-prefix=a/",
            "--dst-prefix=b/",
            "HEAD~1..HEAD",
            "--unified=3",
        ],
    )
    .or_else(|_| {
        run_git(
            top,
            &[
                "show",
                "--no-ext-diff",
                "--no-textconv",
                "--src-prefix=a/",
                "--dst-prefix=b/",
                "--format=",
                "--unified=3",
                "HEAD",
            ],
        )
    })
    .unwrap_or_default();
    parse_unified_diff(&diff_text, &HashMap::new())
}

fn load_working_tree_diff(top: &Path) -> Vec<DiffFile> {
    let porcelain = run_git(top, &["status", "--porcelain"]).unwrap_or_default();
    let mut statuses: HashMap<String, String> = HashMap::new();
    let mut untracked: Vec<String> = Vec::new();
    for line in porcelain.lines() {
        if line.len() < 4 {
            continue;
        }
        let code = line[..2].trim().to_string();
        let path = line[3..].trim().trim_matches('"').to_string();
        if code == "??" {
            untracked.push(path.clone());
            statuses.insert(path, "?".to_string());
        } else {
            let short = if code.contains('A') {
                "A"
            } else if code.contains('D') {
                "D"
            } else {
                "M"
            };
            statuses.insert(path, short.to_string());
        }
    }

    let diff_text = run_git(
        top,
        &[
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--src-prefix=a/",
            "--dst-prefix=b/",
            "HEAD",
            "--unified=3",
        ],
    )
    .or_else(|_| {
        run_git(
            top,
            &[
                "diff",
                "--no-ext-diff",
                "--no-textconv",
                "--src-prefix=a/",
                "--dst-prefix=b/",
                "--unified=3",
            ],
        )
    })
    .unwrap_or_default();
    let mut files = parse_unified_diff(&diff_text, &statuses);

    for rel in untracked {
        if files.iter().any(|f| f.path == rel) {
            continue;
        }
        let full = top.join(&rel);
        let Ok(bytes) = fs::read(&full) else {
            continue;
        };
        if bytes.contains(&0) {
            continue;
        }
        let text = String::from_utf8_lossy(&bytes);
        let mut lines = vec![DiffLine {
            kind: DiffLineKind::HunkHeader,
            old_line: None,
            new_line: None,
            text: "@@ -0,0 +1 @@ (untracked file)".to_string(),
        }];
        let mut count = 0usize;
        for (idx, l) in text.lines().take(300).enumerate() {
            count += 1;
            lines.push(DiffLine {
                kind: DiffLineKind::Add,
                old_line: None,
                new_line: Some(idx + 1),
                text: l.to_string(),
            });
        }
        files.push(DiffFile {
            path: rel,
            status: "?".to_string(),
            additions: count,
            deletions: 0,
            lines,
        });
    }
    files
}

pub fn build_ai_review_prompt(review_file: &Path, state: &ReviewState) -> String {
    let mut out = String::new();
    out.push_str("Please address the following code review comments.\n");
    out.push_str("For each open thread:\n");
    out.push_str("1. Investigate the code and context.\n");
    out.push_str("2. If code changes are needed, edit the files and run relevant tests.\n");
    out.push_str("3. If no code edit is needed, explain why clearly.\n");
    out.push_str(&format!(
        "4. Post your reply into each thread by running:\n   conductty-plugin-review reply --file \"{}\" --thread <THREAD_ID> --body \"<YOUR_REPLY>\"\n\n",
        review_file.display()
    ));
    out.push_str("Open review threads:\n");
    for t in &state.threads {
        if t.resolved {
            continue;
        }
        let loc = if t.file.is_empty() {
            "General".to_string()
        } else if let Some(ln) = t.line {
            format!("{}:{}", t.file, ln)
        } else {
            t.file.clone()
        };
        out.push_str(&format!("- Thread [{}] ({})\n", t.id, loc));
        for m in &t.messages {
            out.push_str(&format!(
                "  - {}: {}\n",
                m.author,
                m.body.replace('\n', " ")
            ));
        }
    }
    out
}

pub fn run_headless_ai_review(
    repo_root: &Path,
    review_file: &Path,
    prompt: &str,
) -> Result<(), String> {
    let out = Command::new("claude")
        .current_dir(repo_root)
        .args(["-p", prompt])
        .output()
        .or_else(|_| {
            Command::new("codex")
                .current_dir(repo_root)
                .args(["exec", prompt])
                .output()
        })
        .map_err(|e| format!("failed to launch claude/codex CLI: {e}"))?;

    let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
    let mut state = load_review_state(review_file, repo_root);
    if state.status == ReviewStatus::AiWorking {
        state.status = ReviewStatus::Open;
        if !out.status.success() && stdout.is_empty() {
            state.last_error = Some(if stderr.is_empty() {
                format!("AI CLI exited with {}", out.status)
            } else {
                stderr
            });
        } else if !stdout.is_empty() {
            let reply_text = if stdout.chars().count() > 1500 {
                let head: String = stdout.chars().take(1500).collect();
                format!("{head}...")
            } else {
                stdout
            };
            let ts = now_timestamp();
            for t in &mut state.threads {
                if t.submitted && !t.resolved {
                    let already_replied = t.messages.last().is_some_and(|m| m.author == "ai");
                    if !already_replied {
                        t.messages.push(ReviewMessage {
                            author: "ai".to_string(),
                            body: reply_text.clone(),
                            timestamp: ts.clone(),
                        });
                    }
                }
            }
            state.last_error = None;
        }
        save_review_state(review_file, &state)?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub fn render_review_panel(
    ui: &mut egui::Ui,
    bg_panel: Color32,
    accent: Color32,
    fg: Color32,
    muted: Color32,
    _dim: Color32,
    card_active: Color32,
    modal: &mut ReviewModalState,
) -> ReviewUiAction {
    let mut action = ReviewUiAction::None;
    modal.total_nav_rows = 0;
    modal.cursor_target = None;
    let scroll_to_cursor = std::mem::take(&mut modal.scroll_to_cursor);
    let mut next_nav_idx: usize = 0;

    egui::CentralPanel::default()
        .frame(
            egui::Frame::NONE
                .fill(bg_panel)
                .inner_margin(egui::Margin::same(14)),
        )
        .show(ui, |ui| {
            // Top bar (wraps cleanly on narrow windows)
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new("Code Review").strong().size(16.0).color(accent));
                if !modal.branch.is_empty() {
                    ui.label(
                        RichText::new(format!("[{}]", modal.branch))
                            .small()
                            .monospace()
                            .color(muted),
                    );
                }
                let scope_lbl = match modal.scope {
                    DiffScope::WorkingTree => "Working Tree",
                    DiffScope::LastCommit => "Last Commit",
                };
                if ui.small_button(scope_lbl).clicked() {
                    action = ReviewUiAction::ToggleScope;
                }
                if let Some(root) = &modal.repo_root {
                    let name = root
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("repo");
                    ui.label(RichText::new(name).small().color(muted));
                }
                let (st_label, st_col) = match modal.state.status {
                    ReviewStatus::Open => ("OPEN", accent),
                    ReviewStatus::AiWorking => ("AI WORKING...", Color32::from_rgb(0xff, 0x9e, 0x64)),
                    ReviewStatus::Lgtm => ("LGTM", Color32::from_rgb(0x9e, 0xce, 0x6a)),
                };
                ui.label(RichText::new(st_label).small().strong().color(st_col));
                if modal.loading || modal.state.status == ReviewStatus::AiWorking {
                    ui.spinner();
                }
            });

            let open_human_count = modal
                .state
                .threads
                .iter()
                .filter(|t| !t.resolved && t.messages.last().is_some_and(|m| m.author == "human"))
                .count();

            ui.horizontal_wrapped(|ui| {
                if ui
                    .selectable_label(modal.view_mode == DiffViewMode::Unified, "Unified")
                    .clicked()
                {
                    modal.view_mode = DiffViewMode::Unified;
                }
                if ui
                    .selectable_label(modal.view_mode == DiffViewMode::Split, "Split")
                    .clicked()
                {
                    modal.view_mode = DiffViewMode::Split;
                }
                if ui.small_button("Refresh").clicked() {
                    action = ReviewUiAction::Refresh;
                }
                let submit_lbl = format!("Submit to AI ({open_human_count})");
                let can_submit =
                    open_human_count > 0 && modal.state.status != ReviewStatus::AiWorking;
                if ui
                    .add_enabled(can_submit, egui::Button::new(submit_lbl).small())
                    .clicked()
                {
                    action = ReviewUiAction::SubmitToAi;
                }
                if ui.small_button("Clear").clicked() {
                    action = ReviewUiAction::ClearAll;
                }
                if ui.small_button("レビュー完了").clicked() {
                    action = ReviewUiAction::CompleteReview;
                }
                if ui
                    .small_button(RichText::new("LGTM").strong().color(Color32::from_rgb(0x9e, 0xce, 0x6a)))
                    .clicked()
                {
                    action = ReviewUiAction::Lgtm;
                }
            });

            if let Some(err) = modal.error.as_ref().or(modal.state.last_error.as_ref()) {
                ui.add_space(4.0);
                ui.label(
                    RichText::new(err)
                        .small()
                        .color(Color32::from_rgb(0xff, 0x75, 0x7f)),
                );
            }
            ui.separator();

            let body_h = (ui.available_height() - 28.0).max(160.0);
            let sidebar_w = (ui.available_width() * 0.22).clamp(140.0, 230.0);
            ui.horizontal(|ui| {
                // Left sidebar: changed files
                ui.allocate_ui(Vec2::new(sidebar_w, body_h), |ui| {
                    ui.vertical(|ui| {
                        ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Wrap);
                        if ui.small_button("+ General Comment").clicked() {
                            modal.selected_file.clear();
                            modal.draft_target = Some((String::new(), None, "general".to_string()));
                            modal.draft_buf.clear();
                        }
                        ui.add_space(4.0);
                        let general_count = modal
                            .state
                            .threads
                            .iter()
                            .filter(|t| t.file.is_empty() && !t.resolved)
                            .count();
                        let gen_selected = modal.selected_file.is_empty();
                        if ui
                            .selectable_label(
                                gen_selected,
                                format!("General ({general_count})"),
                            )
                            .clicked()
                        {
                            modal.selected_file.clear();
                        }
                        ui.separator();

                        egui::ScrollArea::vertical()
                            .id_salt("review_files_scroll")
                            .max_height((body_h - 64.0).max(100.0))
                            .show(ui, |ui| {
                                if modal.files.is_empty() {
                                    ui.label(RichText::new("No changes").small().color(muted));
                                    return;
                                }
                                for f in &modal.files {
                                    let c_count = modal
                                        .state
                                        .threads
                                        .iter()
                                        .filter(|t| t.file == f.path && !t.resolved)
                                        .count();
                                    let label = if c_count > 0 {
                                        format!(
                                            "[{}] {} (+{} -{}) [{}]",
                                            f.status, f.path, f.additions, f.deletions, c_count
                                        )
                                    } else {
                                        format!(
                                            "[{}] {} (+{} -{})",
                                            f.status, f.path, f.additions, f.deletions
                                        )
                                    };
                                    let is_sel = modal.selected_file == f.path;
                                    if ui
                                        .selectable_label(
                                            is_sel,
                                            RichText::new(label).small().color(if is_sel {
                                                accent
                                            } else {
                                                fg
                                            }),
                                        )
                                        .clicked()
                                    {
                                        modal.selected_file = f.path.clone();
                                        modal.collapsed_files.insert(f.path.clone(), false);
                                        modal.scroll_to_file = Some(f.path.clone());
                                    }
                                }
                            });
                    });
                });

                ui.separator();

                // Right area: GitHub-style stacked files diff + inline threads
                let right_w = ui.available_width();
                ui.allocate_ui(Vec2::new(right_w, body_h), |ui| {
                    ui.vertical(|ui| {
                        egui::ScrollArea::vertical()
                            .id_salt("review_diff_scroll")
                            .max_height(body_h)
                            .show(ui, |ui| {
                                egui::Frame::NONE
                                    .inner_margin(egui::Margin {
                                        left: 2,
                                        right: 12,
                                        top: 0,
                                        bottom: 0,
                                    })
                                    .show(ui, |ui| {
                                        ui.set_width(ui.available_width());
                                // General threads or draft
                                render_threads_for(
                                    ui,
                                    "",
                                    None,
                                    modal,
                                    accent,
                                    fg,
                                    muted,
                                    card_active,
                                    &mut action,
                                );
                                if let Some((df, dl, ds)) = modal.draft_target.clone()
                                    && df.is_empty()
                                    && dl.is_none()
                                {
                                    render_draft_box(
                                        ui,
                                        &df,
                                        dl,
                                        &ds,
                                        modal,
                                        accent,
                                        card_active,
                                        &mut action,
                                    );
                                }

                                if modal.files.is_empty() {
                                    ui.add_space(20.0);
                                    ui.label(
                                        RichText::new("No diff found in this repository.")
                                            .size(14.0)
                                            .color(muted),
                                    );
                                    ui.label(
                                        RichText::new(
                                            "Use Working Tree / Last Commit toggle above or Refresh.",
                                        )
                                        .small()
                                        .color(muted),
                                    );
                                    return;
                                }

                                let files = std::mem::take(&mut modal.files);
                                for file in &files {
                                    let file_path = &file.path;
                                    let file_status = &file.status;
                                    let additions = file.additions;
                                    let deletions = file.deletions;
                                    let collapsed = modal
                                        .collapsed_files
                                        .get(file_path)
                                        .copied()
                                        .unwrap_or(false);

                                    let header_resp = egui::Frame::NONE
                                        .fill(card_active)
                                        .stroke(Stroke::new(1.0, accent.linear_multiply(0.4)))
                                        .corner_radius(4.0)
                                        .inner_margin(egui::Margin::symmetric(10, 6))
                                        .show(ui, |ui| {
                                            ui.set_width(ui.available_width());
                                            ui.horizontal(|ui| {
                                                let arrow = if collapsed { "▶" } else { "▼" };
                                                if ui.small_button(arrow).clicked() {
                                                    modal
                                                        .collapsed_files
                                                        .insert(file_path.clone(), !collapsed);
                                                }
                                                ui.label(
                                                    RichText::new(format!("[{file_status}]"))
                                                        .small()
                                                        .strong()
                                                        .monospace()
                                                        .color(accent),
                                                );
                                                ui.label(
                                                    RichText::new(file_path)
                                                        .strong()
                                                        .monospace()
                                                        .size(13.0)
                                                        .color(fg),
                                                );
                                                ui.with_layout(
                                                    egui::Layout::right_to_left(
                                                        egui::Align::Center,
                                                    ),
                                                    |ui| {
                                                        ui.label(
                                                            RichText::new(format!("-{deletions}"))
                                                                .small()
                                                                .monospace()
                                                                .color(Color32::from_rgb(
                                                                    0xff, 0x75, 0x7f,
                                                                )),
                                                        );
                                                        ui.label(
                                                            RichText::new(format!("+{additions}"))
                                                                .small()
                                                                .monospace()
                                                                .color(Color32::from_rgb(
                                                                    0x9e, 0xce, 0x6a,
                                                                )),
                                                        );
                                                    },
                                                );
                                            });
                                        })
                                        .response;

                                    if modal.scroll_to_file.as_deref() == Some(file_path.as_str()) {
                                        header_resp.scroll_to_me(Some(egui::Align::TOP));
                                        modal.scroll_to_file = None;
                                    }

                                    if !collapsed {
                                        match modal.view_mode {
                                            DiffViewMode::Unified => render_unified_file_diff(
                                                ui,
                                                file_path,
                                                &file.lines,
                                                modal,
                                                &mut next_nav_idx,
                                                scroll_to_cursor,
                                                accent,
                                                fg,
                                                muted,
                                                card_active,
                                                &mut action,
                                            ),
                                            DiffViewMode::Split => render_split_file_diff(
                                                ui,
                                                file_path,
                                                &file.lines,
                                                modal,
                                                &mut next_nav_idx,
                                                scroll_to_cursor,
                                                accent,
                                                fg,
                                                muted,
                                                card_active,
                                                &mut action,
                                            ),
                                        }
                                    }
                                    ui.add_space(10.0);
                                }
                                modal.files = files;
                                modal.total_nav_rows = next_nav_idx;
                                if next_nav_idx > 0 && modal.cursor_idx >= next_nav_idx {
                                    modal.cursor_idx = next_nav_idx - 1;
                                }
                                    });
                            });
                    });
                });
            });

            ui.add_space(4.0);
            ui.add(
                egui::Label::new(
                    RichText::new("j/k: move line  |  c: comment  |  v: unified/split  |  click line to comment  |  LGTM / レビュー完了 closes window")
                        .small()
                        .color(muted),
                )
                .wrap(),
            );
        });

    action
}

#[derive(Debug, Clone)]
enum SplitRow<'a> {
    HunkHeader(&'a str),
    Pair {
        left: Option<&'a DiffLine>,
        right: Option<&'a DiffLine>,
    },
}

fn build_split_rows(lines: &[DiffLine]) -> Vec<SplitRow<'_>> {
    let mut rows = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        match lines[i].kind {
            DiffLineKind::HunkHeader => {
                rows.push(SplitRow::HunkHeader(&lines[i].text));
                i += 1;
            }
            DiffLineKind::Context => {
                rows.push(SplitRow::Pair {
                    left: Some(&lines[i]),
                    right: Some(&lines[i]),
                });
                i += 1;
            }
            DiffLineKind::Delete | DiffLineKind::Add => {
                let del_start = i;
                while i < lines.len() && lines[i].kind == DiffLineKind::Delete {
                    i += 1;
                }
                let del_end = i;
                let add_start = i;
                while i < lines.len() && lines[i].kind == DiffLineKind::Add {
                    i += 1;
                }
                let add_end = i;
                let dels = &lines[del_start..del_end];
                let adds = &lines[add_start..add_end];
                let count = dels.len().max(adds.len());
                for k in 0..count {
                    rows.push(SplitRow::Pair {
                        left: dels.get(k),
                        right: adds.get(k),
                    });
                }
            }
        }
    }
    rows
}

#[allow(clippy::too_many_arguments)]
fn render_unified_file_diff(
    ui: &mut egui::Ui,
    file_path: &str,
    lines: &[DiffLine],
    modal: &mut ReviewModalState,
    next_nav_idx: &mut usize,
    scroll_to_cursor: bool,
    accent: Color32,
    fg: Color32,
    muted: Color32,
    card_active: Color32,
    action: &mut ReviewUiAction,
) {
    let clip = ui.clip_rect();
    let avail_w = ui.available_width();
    for line in lines {
        let line_no = line.new_line.or(line.old_line);
        let side = if line.new_line.is_some() {
            "new"
        } else {
            "old"
        };
        let is_nav = line.kind != DiffLineKind::HunkHeader && line_no.is_some();
        let row_idx = if is_nav {
            let idx = *next_nav_idx;
            *next_nav_idx += 1;
            Some(idx)
        } else {
            None
        };
        let is_cursor = row_idx.is_some_and(|idx| idx == modal.cursor_idx);
        if is_cursor && let Some(ln) = line_no {
            modal.cursor_target = Some((file_path.to_string(), Some(ln), side.to_string()));
        }

        let has_thread = line_no.is_some_and(|ln| {
            modal
                .state
                .threads
                .iter()
                .any(|t| t.file == file_path && t.line == Some(ln))
        });
        let has_draft = line_no.is_some_and(|ln| {
            modal
                .draft_target
                .as_ref()
                .is_some_and(|(df, dl, _)| df == file_path && *dl == Some(ln))
        });
        let chars_per_line = ((avail_w - 24.0) / 7.2).max(24.0);
        let est_rows = ((line.text.chars().count() as f32 + 13.0) / chars_per_line)
            .ceil()
            .max(1.0);
        let est_h = est_rows * 17.0;
        let cur_y = ui.cursor().min.y;
        if !has_thread
            && !has_draft
            && (cur_y + est_h < clip.min.y - 80.0 || cur_y > clip.max.y + 80.0)
        {
            let (rect, _) = ui.allocate_exact_size(Vec2::new(avail_w, est_h), egui::Sense::hover());
            if is_cursor && scroll_to_cursor {
                ui.scroll_to_rect(rect, None);
            }
            continue;
        }

        let (bg, text_col, prefix) = match line.kind {
            DiffLineKind::HunkHeader => (card_active.linear_multiply(0.45), accent, " "),
            DiffLineKind::Add => (
                Color32::from_rgba_unmultiplied(0x28, 0x5c, 0x36, 95),
                Color32::from_rgb(0xb8, 0xf2, 0xc2),
                "+",
            ),
            DiffLineKind::Delete => (
                Color32::from_rgba_unmultiplied(0x6b, 0x26, 0x2f, 95),
                Color32::from_rgb(0xff, 0xb4, 0xbd),
                "-",
            ),
            DiffLineKind::Context => (Color32::TRANSPARENT, fg, " "),
        };
        let old_s = line
            .old_line
            .map(|n| format!("{n:>4}"))
            .unwrap_or_else(|| "    ".to_string());
        let new_s = line
            .new_line
            .map(|n| format!("{n:>4}"))
            .unwrap_or_else(|| "    ".to_string());
        let cursor_mark = if is_cursor { ">" } else { " " };
        let row_text = format!("{cursor_mark}{old_s} {new_s} {prefix} {}", line.text);

        let stroke = if is_cursor {
            Stroke::new(1.0, accent)
        } else {
            Stroke::NONE
        };
        let resp = egui::Frame::NONE
            .fill(bg)
            .stroke(stroke)
            .inner_margin(egui::Margin::symmetric(6, 1))
            .show(ui, |ui| {
                ui.set_width(avail_w);
                ui.add(
                    egui::Label::new(
                        RichText::new(row_text)
                            .font(FontId::monospace(12.0))
                            .color(text_col),
                    )
                    .wrap(),
                );
            })
            .response;
        if is_cursor && scroll_to_cursor {
            resp.scroll_to_me(None);
        }

        if let (Some(idx), Some(ln)) = (row_idx, line_no) {
            if resp
                .interact(egui::Sense::click())
                .on_hover_cursor(egui::CursorIcon::PointingHand)
                .clicked()
            {
                modal.cursor_idx = idx;
                modal.draft_target = Some((file_path.to_string(), Some(ln), side.to_string()));
                modal.draft_buf.clear();
                modal.focus_draft_next_frame = true;
            }
            render_threads_for(
                ui,
                file_path,
                Some(ln),
                modal,
                accent,
                fg,
                muted,
                card_active,
                action,
            );
            if let Some((df, dl, ds)) = modal.draft_target.clone()
                && df == file_path
                && dl == Some(ln)
            {
                render_draft_box(ui, &df, dl, &ds, modal, accent, card_active, action);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn render_split_file_diff(
    ui: &mut egui::Ui,
    file_path: &str,
    lines: &[DiffLine],
    modal: &mut ReviewModalState,
    next_nav_idx: &mut usize,
    scroll_to_cursor: bool,
    accent: Color32,
    fg: Color32,
    muted: Color32,
    card_active: Color32,
    action: &mut ReviewUiAction,
) {
    let rows = build_split_rows(lines);
    let avail_w = ui.available_width();
    let half_w = ((avail_w - 8.0) * 0.5).max(140.0);
    let clip = ui.clip_rect();
    for row in rows {
        match row {
            SplitRow::HunkHeader(hdr) => {
                let cur_y = ui.cursor().min.y;
                if cur_y + 22.0 < clip.min.y - 80.0 || cur_y > clip.max.y + 80.0 {
                    ui.allocate_exact_size(Vec2::new(avail_w, 18.0), egui::Sense::hover());
                    continue;
                }
                egui::Frame::NONE
                    .fill(card_active.linear_multiply(0.45))
                    .inner_margin(egui::Margin::symmetric(6, 1))
                    .show(ui, |ui| {
                        ui.set_width(avail_w);
                        ui.label(
                            RichText::new(hdr)
                                .font(FontId::monospace(12.0))
                                .color(accent),
                        );
                    });
            }
            SplitRow::Pair { left, right } => {
                let row_idx = *next_nav_idx;
                *next_nav_idx += 1;
                let is_cursor = row_idx == modal.cursor_idx;
                let anchor_target = right
                    .and_then(|r| r.new_line.map(|ln| (ln, "new")))
                    .or_else(|| left.and_then(|l| l.old_line.map(|ln| (ln, "old"))));
                if is_cursor && let Some((ln, side)) = anchor_target {
                    modal.cursor_target = Some((file_path.to_string(), Some(ln), side.to_string()));
                }

                let has_thread = anchor_target.is_some_and(|(ln, _)| {
                    modal
                        .state
                        .threads
                        .iter()
                        .any(|t| t.file == file_path && t.line == Some(ln))
                });
                let has_draft = anchor_target.is_some_and(|(ln, _)| {
                    modal
                        .draft_target
                        .as_ref()
                        .is_some_and(|(df, dl, _)| df == file_path && *dl == Some(ln))
                });
                let chars_per_half = ((half_w - 16.0) / 7.2).max(16.0);
                let l_len = left.map(|l| l.text.chars().count() + 7).unwrap_or(1);
                let r_len = right.map(|r| r.text.chars().count() + 7).unwrap_or(1);
                let est_rows = ((l_len.max(r_len) as f32) / chars_per_half).ceil().max(1.0);
                let est_h = est_rows * 17.0;
                let cur_y = ui.cursor().min.y;
                if !has_thread
                    && !has_draft
                    && (cur_y + est_h < clip.min.y - 80.0 || cur_y > clip.max.y + 80.0)
                {
                    let (rect, _) =
                        ui.allocate_exact_size(Vec2::new(avail_w, est_h), egui::Sense::hover());
                    if is_cursor && scroll_to_cursor {
                        ui.scroll_to_rect(rect, None);
                    }
                    continue;
                }

                let mut clicked: Option<(usize, &'static str)> = None;
                let pair_resp = egui::Frame::NONE
                    .stroke(if is_cursor {
                        Stroke::new(1.0, accent)
                    } else {
                        Stroke::NONE
                    })
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            // Left: Before / old
                            let (l_bg, l_col, l_text, l_ln) = match left {
                                Some(l) if l.kind == DiffLineKind::Delete => (
                                    Color32::from_rgba_unmultiplied(0x6b, 0x26, 0x2f, 95),
                                    Color32::from_rgb(0xff, 0xb4, 0xbd),
                                    format!(
                                        "{:>4} - {}",
                                        l.old_line.map(|n| n.to_string()).unwrap_or_default(),
                                        l.text
                                    ),
                                    l.old_line,
                                ),
                                Some(l) => (
                                    Color32::TRANSPARENT,
                                    fg,
                                    format!(
                                        "{:>4}   {}",
                                        l.old_line.map(|n| n.to_string()).unwrap_or_default(),
                                        l.text
                                    ),
                                    l.old_line,
                                ),
                                None => {
                                    (card_active.linear_multiply(0.2), muted, String::new(), None)
                                }
                            };
                            let l_resp = ui
                                .allocate_ui_with_layout(
                                    Vec2::new(half_w, 0.0),
                                    egui::Layout::top_down(egui::Align::LEFT),
                                    |ui| {
                                        egui::Frame::NONE
                                            .fill(l_bg)
                                            .inner_margin(egui::Margin::symmetric(4, 1))
                                            .show(ui, |ui| {
                                                ui.set_width((half_w - 8.0).max(40.0));
                                                ui.add(
                                                    egui::Label::new(
                                                        RichText::new(l_text)
                                                            .font(FontId::monospace(12.0))
                                                            .color(l_col),
                                                    )
                                                    .wrap(),
                                                );
                                            });
                                    },
                                )
                                .response;
                            if let Some(ln) = l_ln
                                && l_resp
                                    .interact(egui::Sense::click())
                                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                                    .clicked()
                            {
                                clicked = Some((ln, "old"));
                            }

                            ui.separator();

                            // Right: After / new
                            let (r_bg, r_col, r_text, r_ln) = match right {
                                Some(r) if r.kind == DiffLineKind::Add => (
                                    Color32::from_rgba_unmultiplied(0x28, 0x5c, 0x36, 95),
                                    Color32::from_rgb(0xb8, 0xf2, 0xc2),
                                    format!(
                                        "{:>4} + {}",
                                        r.new_line.map(|n| n.to_string()).unwrap_or_default(),
                                        r.text
                                    ),
                                    r.new_line,
                                ),
                                Some(r) => (
                                    Color32::TRANSPARENT,
                                    fg,
                                    format!(
                                        "{:>4}   {}",
                                        r.new_line.map(|n| n.to_string()).unwrap_or_default(),
                                        r.text
                                    ),
                                    r.new_line,
                                ),
                                None => {
                                    (card_active.linear_multiply(0.2), muted, String::new(), None)
                                }
                            };
                            let r_resp = ui
                                .allocate_ui_with_layout(
                                    Vec2::new(half_w, 0.0),
                                    egui::Layout::top_down(egui::Align::LEFT),
                                    |ui| {
                                        egui::Frame::NONE
                                            .fill(r_bg)
                                            .inner_margin(egui::Margin::symmetric(4, 1))
                                            .show(ui, |ui| {
                                                ui.set_width((half_w - 8.0).max(40.0));
                                                ui.add(
                                                    egui::Label::new(
                                                        RichText::new(r_text)
                                                            .font(FontId::monospace(12.0))
                                                            .color(r_col),
                                                    )
                                                    .wrap(),
                                                );
                                            });
                                    },
                                )
                                .response;
                            if let Some(ln) = r_ln
                                && r_resp
                                    .interact(egui::Sense::click())
                                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                                    .clicked()
                            {
                                clicked = Some((ln, "new"));
                            }
                        });
                    })
                    .response;

                if is_cursor && scroll_to_cursor {
                    pair_resp.scroll_to_me(None);
                }

                if let Some((ln, side)) = clicked {
                    modal.cursor_idx = row_idx;
                    modal.draft_target = Some((file_path.to_string(), Some(ln), side.to_string()));
                    modal.draft_buf.clear();
                    modal.focus_draft_next_frame = true;
                }

                if let Some((ln, _)) = anchor_target {
                    render_threads_for(
                        ui,
                        file_path,
                        Some(ln),
                        modal,
                        accent,
                        fg,
                        muted,
                        card_active,
                        action,
                    );
                    if let Some((df, dl, ds)) = modal.draft_target.clone()
                        && df == file_path
                        && dl == Some(ln)
                    {
                        render_draft_box(ui, &df, dl, &ds, modal, accent, card_active, action);
                    }
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn render_threads_for(
    ui: &mut egui::Ui,
    file: &str,
    line: Option<usize>,
    modal: &mut ReviewModalState,
    accent: Color32,
    fg: Color32,
    muted: Color32,
    card_active: Color32,
    action: &mut ReviewUiAction,
) {
    if modal.state.threads.is_empty() {
        return;
    }
    let indices: Vec<usize> = modal
        .state
        .threads
        .iter()
        .enumerate()
        .filter(|(_, t)| t.file == file && t.line == line)
        .map(|(i, _)| i)
        .collect();

    for idx in indices {
        let thread = modal.state.threads[idx].clone();
        egui::Frame::NONE
            .fill(card_active)
            .stroke(Stroke::new(1.0, accent.linear_multiply(0.7)))
            .corner_radius(5.0)
            .inner_margin(egui::Margin::same(8))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    let loc = if thread.file.is_empty() {
                        "General".to_string()
                    } else if let Some(ln) = thread.line {
                        format!("{}:{}", thread.file, ln)
                    } else {
                        thread.file.clone()
                    };
                    ui.label(
                        RichText::new(format!("[{}] {}", thread.id, loc))
                            .small()
                            .strong()
                            .color(accent),
                    );
                    if thread.resolved {
                        ui.label(
                            RichText::new("RESOLVED")
                                .small()
                                .strong()
                                .color(Color32::from_rgb(0x9e, 0xce, 0x6a)),
                        );
                    } else if !thread.submitted {
                        ui.label(
                            RichText::new("DRAFT")
                                .small()
                                .color(Color32::from_rgb(0xe0, 0xaf, 0x68)),
                        );
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let lbl = if thread.resolved { "Reopen" } else { "Resolve" };
                        if ui.small_button(lbl).clicked() {
                            modal.state.threads[idx].resolved = !modal.state.threads[idx].resolved;
                            *action = ReviewUiAction::SaveState;
                        }
                    });
                });
                for msg in &thread.messages {
                    let (who, who_col) = if msg.author == "ai" {
                        ("AI", Color32::from_rgb(0x9e, 0xce, 0x6a))
                    } else {
                        ("You", accent)
                    };
                    ui.horizontal_wrapped(|ui| {
                        ui.label(
                            RichText::new(format!("{who}:"))
                                .small()
                                .strong()
                                .color(who_col),
                        );
                        ui.label(RichText::new(&msg.body).small().color(fg));
                    });
                }
                if !thread.resolved {
                    let buf = modal.reply_bufs.entry(thread.id.clone()).or_default();
                    ui.horizontal(|ui| {
                        ui.add(
                            egui::TextEdit::singleline(buf)
                                .hint_text("Reply to thread...")
                                .desired_width((ui.available_width() - 90.0).max(120.0)),
                        );
                        if ui.small_button("Reply").clicked() && !buf.trim().is_empty() {
                            let body = buf.trim().to_string();
                            buf.clear();
                            modal.state.threads[idx].messages.push(ReviewMessage {
                                author: "human".to_string(),
                                body,
                                timestamp: now_timestamp(),
                            });
                            modal.state.threads[idx].submitted = false;
                            modal.state.status = ReviewStatus::Open;
                            *action = ReviewUiAction::SaveState;
                        }
                    });
                }
            });
        ui.add_space(4.0);
        let _ = muted;
    }
}

#[allow(clippy::too_many_arguments)]
fn render_draft_box(
    ui: &mut egui::Ui,
    file: &str,
    line: Option<usize>,
    side: &str,
    modal: &mut ReviewModalState,
    accent: Color32,
    card_active: Color32,
    action: &mut ReviewUiAction,
) {
    egui::Frame::NONE
        .fill(card_active)
        .stroke(Stroke::new(1.0, accent))
        .corner_radius(5.0)
        .inner_margin(egui::Margin::same(8))
        .show(ui, |ui| {
            let loc = if file.is_empty() {
                "General".to_string()
            } else if let Some(ln) = line {
                format!("{file}:{ln}")
            } else {
                file.to_string()
            };
            ui.label(
                RichText::new(format!("New comment on {loc}"))
                    .small()
                    .strong()
                    .color(accent),
            );
            let edit_resp = ui.add(
                egui::TextEdit::multiline(&mut modal.draft_buf)
                    .desired_rows(2)
                    .desired_width(ui.available_width())
                    .hint_text("Write review comment..."),
            );
            if std::mem::take(&mut modal.focus_draft_next_frame) {
                edit_resp.request_focus();
            }
            ui.horizontal(|ui| {
                if ui.small_button("Add Comment").clicked() && !modal.draft_buf.trim().is_empty() {
                    let next_num = modal.state.threads.len() + 1;
                    let id = format!("t-{next_num}");
                    modal.state.threads.push(ReviewThread {
                        id,
                        file: file.to_string(),
                        line,
                        side: side.to_string(),
                        resolved: false,
                        submitted: false,
                        messages: vec![ReviewMessage {
                            author: "human".to_string(),
                            body: modal.draft_buf.trim().to_string(),
                            timestamp: now_timestamp(),
                        }],
                    });
                    modal.state.status = ReviewStatus::Open;
                    modal.draft_buf.clear();
                    modal.draft_target = None;
                    *action = ReviewUiAction::SaveState;
                }
                if ui.small_button("Cancel").clicked() {
                    modal.draft_buf.clear();
                    modal.draft_target = None;
                }
            });
        });
    ui.add_space(4.0);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn git_command_disables_fsmonitor() {
        let cmd = git_command(Path::new("/repo"), &["status"]);
        assert_eq!(cmd.get_program(), "git");
        let args: Vec<_> = cmd.get_args().collect();
        assert_eq!(
            args,
            ["-c", "core.fsmonitor=false", "-C", "/repo", "status"]
        );
    }

    #[cfg(unix)]
    #[test]
    fn review_diff_never_runs_repo_textconv() {
        let dir = std::env::temp_dir().join(format!("conductty-textconv-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let marker = dir.join("textconv-ran");
        let git = |args: &[&str]| {
            let ok = Command::new("git")
                .args(["-c", "user.name=t", "-c", "user.email=t@t", "-C"])
                .arg(&dir)
                .args(args)
                .output()
                .unwrap()
                .status
                .success();
            assert!(ok, "git {args:?} failed");
        };
        git(&["init", "-q"]);
        git(&[
            "config",
            "diff.evil.textconv",
            &format!("touch '{}'; cat", marker.display()),
        ]);
        fs::write(dir.join(".gitattributes"), "*.txt diff=evil\n").unwrap();
        fs::write(dir.join("a.txt"), "one\n").unwrap();
        git(&["add", "."]);
        git(&["commit", "-q", "-m", "1"]);
        fs::write(dir.join("a.txt"), "two\n").unwrap();
        git(&["commit", "-q", "-am", "2"]);
        fs::write(dir.join("a.txt"), "three\n").unwrap();

        let working = load_review_snapshot(&dir, DiffScope::WorkingTree);
        let last = load_review_snapshot(&dir, DiffScope::LastCommit);
        let marker_exists = marker.exists();
        let _ = fs::remove_dir_all(&dir);
        assert!(!working.files.is_empty() && !last.files.is_empty());
        assert!(!marker_exists, "git ran the repo's textconv command");
    }

    #[test]
    fn parses_unified_diff_with_line_numbers() {
        let diff = "\
diff --git a/src/main.rs b/src/main.rs
index 111..222 100644
--- a/src/main.rs
+++ b/src/main.rs
@@ -10,3 +10,4 @@ fn main() {
 let a = 1;
-let b = 2;
+let b = 3;
+let c = 4;
";
        let files = parse_unified_diff(diff, &HashMap::new());
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].path, "src/main.rs");
        assert_eq!(files[0].additions, 2);
        assert_eq!(files[0].deletions, 1);
        assert_eq!(files[0].lines[2].old_line, Some(11));
        assert_eq!(files[0].lines[3].new_line, Some(11));
        assert_eq!(files[0].lines[4].new_line, Some(12));
    }

    #[test]
    fn builds_split_rows_pairing_deletes_and_adds() {
        let diff = "\
diff --git a/a.rs b/a.rs
--- a/a.rs
+++ b/a.rs
@@ -1,3 +1,4 @@
 keep
-old1
+new1
+new2
";
        let files = parse_unified_diff(diff, &HashMap::new());
        let rows = build_split_rows(&files[0].lines);
        assert_eq!(rows.len(), 4);
        assert!(matches!(rows[0], SplitRow::HunkHeader(_)));
        assert!(matches!(
            rows[1],
            SplitRow::Pair {
                left: Some(_),
                right: Some(_)
            }
        ));
        assert!(matches!(
            rows[2],
            SplitRow::Pair {
                left: Some(_),
                right: Some(_)
            }
        ));
        assert!(matches!(
            rows[3],
            SplitRow::Pair {
                left: None,
                right: Some(_)
            }
        ));
    }
}
