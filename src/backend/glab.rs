use crate::backend::json::{join, nested_str, num, s};
use crate::backend::{Backend, NewMr, Row, Tab};
use crate::format::relative_time_str;
use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use serde_json::Value;

pub struct GlabBackend;

fn to_row(tab: Tab, v: &Value, now: DateTime<Utc>) -> Row {
    let updated = relative_time_str(&s(v, "updated_at"), now);
    let cells = match tab {
        Tab::Issues => vec![
            num(v, "iid"),
            s(v, "title"),
            join(v, "labels", None), // GitLab labels are plain strings
            s(v, "state"),
            nested_str(v, "author", "username"),
            updated,
        ],
        Tab::MergeRequests => {
            let src = s(v, "source_branch");
            let dst = s(v, "target_branch");
            vec![
                num(v, "iid"),
                mr_readiness(v),
                s(v, "title"),
                if src.is_empty() && dst.is_empty() { String::new() } else { format!("{src} → {dst}") },
                join(v, "labels", None),
                s(v, "state"),
                nested_str(v, "author", "username"),
                updated,
            ]
        }
        Tab::Pipelines => {
            let dur = v.get("duration").and_then(Value::as_f64)
                .map(|d| crate::format::duration_str(d as i64))
                .unwrap_or_else(|| crate::format::duration_between(&s(v, "created_at"), &s(v, "updated_at")));
            vec![num(v, "id"), s(v, "status"), s(v, "ref"), s(v, "source"), nested_str(v, "user", "username"), dur, updated]
        }
        Tab::Runners => vec![num(v, "id"), s(v, "description"), s(v, "status")],
        Tab::Releases => vec![
            s(v, "tag_name"),
            s(v, "name"),
            relative_time_str(&s(v, "released_at"), now),
        ],
        Tab::Tags => vec![
            s(v, "name"),
            nested_str(v, "commit", "short_id"),
            nested_str(v, "commit", "author_name"),
            nested_str(v, "commit", "title"),
        ],
        Tab::Branches => vec![
            s(v, "name"),
            // Branches have no owner of their own; whoever last committed on it
            // is who you'd go ask about it.
            nested_str(v, "commit", "author_name"),
            protected_label(v),
            nested_str(v, "commit", "short_id"),
        ],
        Tab::Commits => vec![
            s(v, "short_id"),
            first_line(&s(v, "title")),
            s(v, "author_name"),
            relative_time_str(&s(v, "created_at"), now),
        ],
        Tab::Todos => vec![
            nested_str(v, "project", "name"),
            s(v, "body"),
            updated,
        ],
        Tab::Milestones => vec![s(v, "title"), s(v, "state"), s(v, "due_date")],
        Tab::Members => vec![
            s(v, "username"),
            s(v, "name"),
            crate::backend::role_name(v.get("access_level").and_then(Value::as_u64).unwrap_or(0)),
            s(v, "state"),
        ],
    };
    let id = match tab {
        Tab::Issues | Tab::MergeRequests | Tab::Milestones => num(v, "iid"),
        Tab::Pipelines | Tab::Runners | Tab::Todos => num(v, "id"),
        Tab::Releases => s(v, "tag_name"),
        Tab::Tags | Tab::Branches => s(v, "name"),
        Tab::Commits => s(v, "id"), // full sha, for the commit diff
        Tab::Members => s(v, "username"),
    };
    Row { id, cells, web_url: s(v, "web_url"), raw: v.clone() }
}

/// Compact merge-readiness indicator for an MR row.
/// Uses head_pipeline.status for CI, merge_status/has_conflicts for conflicts,
/// and approved_by count for approvals.
fn mr_readiness(v: &Value) -> String {
    let ci = v
        .get("head_pipeline")
        .and_then(|p| p.get("status"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let conflicts = matches!(
        v.get("detailed_merge_status")
            .and_then(Value::as_str)
            .or_else(|| v.get("merge_status").and_then(Value::as_str)),
        Some("cannot_be_merged" | "conflict")
    ) || v.get("has_conflicts").and_then(Value::as_bool) == Some(true);
    let approvals = v
        .get("approved_by")
        .and_then(Value::as_array)
        .map(|a| a.len())
        .unwrap_or(0);
    let mut parts = String::new();
    if conflicts {
        parts.push('⚠');
    } else {
        match ci {
            "success" | "passed" => parts.push('✓'),
            "failed" | "canceled" | "cancelled" => parts.push('✗'),
            "running" | "pending" | "created" => parts.push('●'),
            _ => {}
        }
    }
    if approvals > 0 {
        if !parts.is_empty() {
            parts.push(' ');
        }
        parts.push('↑');
        parts.push_str(&approvals.to_string());
    }
    parts
}

/// "protected" (for coloring) when a branch is protected, else "".
fn protected_label(v: &Value) -> String {
    if v.get("protected").and_then(Value::as_bool) == Some(true) {
        "protected".to_string()
    } else {
        String::new()
    }
}

/// First line of a (possibly multi-line) commit message.
fn first_line(s: &str) -> String {
    s.lines().next().unwrap_or("").to_string()
}

pub fn parse(tab: Tab, json: &str, now: DateTime<Utc>) -> Result<Vec<Row>> {
    let value: Value = serde_json::from_str(json).context("invalid JSON from glab")?;
    let arr = value.as_array().context("expected a JSON array from glab")?;
    let mut rows: Vec<Row> = arr.iter().map(|v| to_row(tab, v, now)).collect();
    crate::backend::sort_rows(tab, &mut rows);
    Ok(rows)
}

/// Extract a GitLab project path (`group/subgroup/repo`) from a git remote URL.
/// Handles `https://host/a/b/c(.git)`, `ssh://git@host:22/a/b/c`, and scp-style
/// `git@host:a/b/c(.git)`.
fn project_path_from_url(url: &str) -> Option<String> {
    crate::backend::repo_from_url(url)
}

/// The current repo's GitLab project path. Honors an active repo override (set by
/// the `P` picker); otherwise reads `origin` or the first git remote.
fn current_project() -> Result<String> {
    if let Some(repo) = crate::backend::repo_override() {
        return Ok(repo);
    }
    let get = |name: &str| crate::backend::run("git", &["remote", "get-url", name]).ok();
    let url = get("origin")
        .or_else(|| {
            let remotes = crate::backend::run("git", &["remote"]).ok()?;
            get(remotes.split_whitespace().next()?)
        })
        .context("no git remote found — run glabtui inside your GitLab repo")?;
    project_path_from_url(&url).context("could not parse project path from git remote URL")
}

/// Run a `glab` command, scoping subcommands to the repo override with `-R` when
/// one is active. `api` calls and any call that already scopes itself (`--project`)
/// are left alone — they embed the override-aware project path themselves.
fn glab_run(args: &[&str]) -> Result<String> {
    if args.first() != Some(&"api")
        && !args.contains(&"--project")
        && let Some(repo) = crate::backend::repo_override()
    {
        let mut scoped: Vec<String> = args.iter().map(|s| s.to_string()).collect();
        scoped.push("-R".into());
        scoped.push(repo);
        let argv: Vec<&str> = scoped.iter().map(String::as_str).collect();
        return crate::backend::run("glab", &argv);
    }
    crate::backend::run("glab", args)
}

fn owned(args: &[&str]) -> Vec<String> {
    args.iter().map(|s| s.to_string()).collect()
}

fn glab_act_args(action: crate::backend::Action, id: &str) -> Option<Vec<String>> {
    use crate::backend::Action::*;
    Some(match action {
        IssueClose => owned(&["issue", "close", id]),
        IssueReopen => owned(&["issue", "reopen", id]),
        MrApprove => owned(&["mr", "approve", id]),
        // `M` means merge now, like `gh pr merge --merge`. glab otherwise turns on
        // auto-merge whenever the MR has a pipeline: a running one leaves the MR open,
        // a failed one makes glab refuse outright — even where GitLab would merge.
        MrMerge => owned(&["mr", "merge", id, "--yes", "--auto-merge=false"]),
        MrClose => owned(&["mr", "close", id]),
        MrReopen => owned(&["mr", "reopen", id]),
        PipelineCancel => owned(&["ci", "cancel", "pipeline", id]),
        PipelineRetry => return None, // no CLI pipeline-retry; act() uses the API
    })
}

/// URL-encode a GitLab project path for use in an `api projects/<path>/...` call.
fn encode_project(path: &str) -> String {
    path.replace('/', "%2F")
}

/// The `glab api` endpoint to retry a pipeline (GitLab has no CLI pipeline-retry).
fn glab_retry_path(project: &str, id: &str) -> String {
    format!("projects/{}/pipelines/{}/retry", encode_project(project), id)
}

fn glab_comment_args(tab: Tab, id: &str, body: &str) -> Vec<String> {
    let res = if tab == Tab::MergeRequests { "mr" } else { "issue" };
    owned(&[res, "note", id, "-m", body])
}

/// POST args for creating a merge request through the REST API.
///
/// `glab mr create` is not usable here: it shells out to git and fails with
/// "not a git repository" whenever gitsmith runs outside a checkout — which is
/// exactly the case the repo picker exists for. The API needs no local repo,
/// never prompts, and never opens $EDITOR. `-f` (raw-field) keeps every value a
/// literal string, so a title of "123" or "@notes" is sent as typed.
fn glab_mr_api_args(project: &str, source: &str, target: &str, mr: &NewMr) -> Vec<String> {
    let path = format!("projects/{}/merge_requests", encode_project(project));
    owned(&[
        "api",
        "--method",
        "POST",
        &path,
        "-f",
        &format!("source_branch={source}"),
        "-f",
        &format!("target_branch={target}"),
        "-f",
        &format!("title={}", mr.title),
        "-f",
        &format!("description={}", mr.description),
    ])
}

/// POST args for creating an issue — same reasoning as [`glab_mr_api_args`].
fn glab_issue_api_args(project: &str, title: &str, description: &str) -> Vec<String> {
    let path = format!("projects/{}/issues", encode_project(project));
    owned(&[
        "api",
        "--method",
        "POST",
        &path,
        "-f",
        &format!("title={title}"),
        "-f",
        &format!("description={description}"),
    ])
}

/// Look up a user's numeric id by username — any instance answers `/users`.
fn user_id(username: &str) -> Result<u64> {
    let out = glab_run(&["api", &format!("users?username={username}")])?;
    let value: Value = serde_json::from_str(&out).context("could not read the user list")?;
    value
        .as_array()
        .and_then(|a| a.first())
        .and_then(|u| u.get("id"))
        .and_then(Value::as_u64)
        .with_context(|| format!("no user named `{username}` on this host"))
}

/// The project's default branch, for when the form leaves Target blank. Every
/// instance answers this on the project endpoint, so nothing here is host- or
/// account-specific.
fn default_branch(project: &str) -> Result<String> {
    let path = format!("projects/{}", encode_project(project));
    let out = glab_run(&["api", &path])?;
    let value: Value = serde_json::from_str(&out).context("could not read the project")?;
    let branch = s(&value, "default_branch");
    if branch.is_empty() {
        anyhow::bail!("could not determine the default branch — fill in the Target branch field");
    }
    Ok(branch)
}

fn glab_diff_args(id: &str) -> Vec<String> {
    owned(&["mr", "diff", id])
}

/// `glab api` notes endpoint for an issue or MR's comment thread.
fn glab_comments_path(tab: Tab, enc_project: &str, id: &str) -> String {
    let resource = if tab == Tab::MergeRequests { "merge_requests" } else { "issues" };
    format!("projects/{enc_project}/{resource}/{id}/notes")
}

fn glab_jobs_path(enc_project: &str, pipeline_id: &str) -> String {
    format!("projects/{enc_project}/pipelines/{pipeline_id}/jobs?per_page=100")
}

/// Trigger/bridge jobs of a pipeline (parent pipelines with downstream/child
/// pipelines expose these instead of `jobs`).
fn glab_bridges_path(enc_project: &str, pipeline_id: &str) -> String {
    format!("projects/{enc_project}/pipelines/{pipeline_id}/bridges?per_page=100")
}

fn glab_job_trace_path(enc_project: &str, job_id: &str) -> String {
    format!("projects/{enc_project}/jobs/{job_id}/trace")
}

fn glab_job_act_path(enc_project: &str, job_id: &str, action: crate::backend::JobAction) -> String {
    let verb = match action {
        crate::backend::JobAction::Retry => "retry",
        crate::backend::JobAction::Cancel => "cancel",
        crate::backend::JobAction::Play => "play",
    };
    format!("projects/{enc_project}/jobs/{job_id}/{verb}")
}

/// Fetch pipelines via GitLab GraphQL (returns user info the REST list lacks).
/// Returns a JSON array shaped like the REST response so `parse()` can handle it.
fn graphql_pipelines(project: &str, page: u32) -> Result<String> {
    let per = crate::backend::PER_PAGE;
    let first = per * page;
    let query = format!(
        r#"{{ project(fullPath: "{}") {{ pipelines(first: {}) {{ nodes {{ id iid status ref source user {{ username }} duration createdAt updatedAt }} }} }} }}"#,
        project.replace('"', r#"\""#),
        first,
    );
    let out = glab_run(&["api", "graphql", "-f", &format!("query={query}")])?;
    let gql: Value = serde_json::from_str(&out).context("invalid GraphQL JSON")?;
    if let Some(errs) = gql.get("errors").and_then(Value::as_array) {
        if !errs.is_empty() {
            anyhow::bail!("GraphQL error: {}", errs[0]);
        }
    }
    let nodes = gql
        .pointer("/data/project/pipelines/nodes")
        .and_then(Value::as_array)
        .context("no pipeline nodes in GraphQL response")?;
    let skip = (per * (page - 1)) as usize;
    let page_nodes = nodes.iter().skip(skip);
    let pipelines: Vec<Value> = page_nodes
        .filter_map(|n| {
            let gid = n["id"].as_str()?;
            let id: u64 = gid.rsplit('/').next()?.parse().ok()?;
            Some(serde_json::json!({
                "id": id,
                "status": n["status"].as_str().unwrap_or("").to_lowercase(),
                "ref": n["ref"],
                "source": n["source"].as_str().unwrap_or("").to_lowercase(),
                "user": {"username": n["user"]["username"]},
                "duration": n["duration"],
                "created_at": n["createdAt"],
                "updated_at": n["updatedAt"],
                "web_url": ""
            }))
        })
        .collect();
    Ok(serde_json::to_string(&pipelines)?)
}

/// Add paging to a `glab` invocation: query params for raw `api` paths, flags
/// for the list subcommands (both accept `--per-page` / `--page`).
fn paged(mut args: Vec<String>, page: u32) -> Vec<String> {
    let per = crate::backend::PER_PAGE;
    if args.first().map(String::as_str) == Some("api") {
        if let Some(path) = args.get_mut(1) {
            let sep = if path.contains('?') { '&' } else { '?' };
            path.push_str(&format!("{sep}per_page={per}&page={page}"));
        }
    } else {
        args.push("--per-page".into());
        args.push(per.to_string());
        args.push("--page".into());
        args.push(page.to_string());
    }
    args
}

impl Backend for GlabBackend {
    fn list(&self, tab: Tab, page: u32) -> Result<Vec<Row>> {
        // High-level `glab <res> list --output json` subcommands resolve the
        // current repo's project and emit the raw API JSON array the parser
        // consumes. `glab api projects/...` is avoided (placeholder substitution
        // is unreliable on self-hosted hosts); `todos` has no project scope so it
        // stays on the api endpoint; `milestone list` is the one subcommand that
        // does NOT auto-resolve the repo, so it needs an explicit --project.
        // ponytail: defaults to open items; `page` walks the rest in the background.
        if tab == Tab::Pipelines {
            let project = current_project()?;
            if let Ok(json) = graphql_pipelines(&project, page) {
                return parse(Tab::Pipelines, &json, Utc::now());
            }
        }
        let args = match tab {
            // `--all` covers every state: an issue you want to reopen is closed,
            // and the default listing hides exactly those.
            Tab::Issues => owned(&["issue", "list", "--all", "--output", "json"]),
            Tab::MergeRequests => vec![
                "api".into(),
                format!("projects/{}/merge_requests?state=all", encode_project(&current_project()?)),
            ],
            Tab::Pipelines => vec![
                "api".into(),
                format!("projects/{}/pipelines", encode_project(&current_project()?)),
            ],
            Tab::Runners => owned(&["runner", "list", "--output", "json"]),
            Tab::Releases => owned(&["release", "list", "--output", "json"]),
            Tab::Tags => vec![
                "api".into(),
                format!("projects/{}/repository/tags", encode_project(&current_project()?)),
            ],
            Tab::Branches => vec![
                "api".into(),
                format!("projects/{}/repository/branches", encode_project(&current_project()?)),
            ],
            Tab::Commits => vec![
                "api".into(),
                format!("projects/{}/repository/commits", encode_project(&current_project()?)),
            ],
            Tab::Todos => owned(&["api", "todos"]),
            // `members/all` includes group-inherited access, which is what
            // "who can touch this project" actually means.
            Tab::Members => vec![
                "api".into(),
                format!("projects/{}/members/all", encode_project(&current_project()?)),
            ],
            Tab::Milestones => vec![
                "milestone".into(),
                "list".into(),
                "--project".into(),
                current_project()?,
                "--output".into(),
                "json".into(),
            ],
        };
        let args = paged(args, page);
        let argv: Vec<&str> = args.iter().map(String::as_str).collect();
        let out = glab_run(&argv)?;
        parse(tab, &out, Utc::now())
    }

    fn act(&self, action: crate::backend::Action, id: &str) -> Result<String> {
        let Some(args) = glab_act_args(action, id) else {
            // PipelineRetry: POST the pipeline-retry API endpoint. Its output is
            // the pipeline JSON, nothing to show a person.
            let project = current_project()?;
            let path = glab_retry_path(&project, id);
            glab_run(&["api", "--method", "POST", &path])?;
            return Ok(String::new());
        };
        let argv: Vec<&str> = args.iter().map(String::as_str).collect();
        glab_run(&argv)
    }

    fn comment(&self, tab: Tab, id: &str, body: &str) -> Result<()> {
        let args = glab_comment_args(tab, id, body);
        let argv: Vec<&str> = args.iter().map(String::as_str).collect();
        glab_run(&argv)?;
        Ok(())
    }

    fn diff(&self, _tab: crate::backend::Tab, id: &str) -> Result<String> {
        let args = glab_diff_args(id);
        let argv: Vec<&str> = args.iter().map(String::as_str).collect();
        glab_run(&argv)
    }

    fn comments(&self, tab: Tab, id: &str) -> Result<String> {
        let project = current_project()?;
        let path = glab_comments_path(tab, &encode_project(&project), id);
        crate::backend::run("glab", &["api", &path])
    }

    fn jobs(&self, pipeline_id: &str) -> Result<String> {
        let enc = encode_project(&current_project()?);
        let jobs = crate::backend::run("glab", &["api", &glab_jobs_path(&enc, pipeline_id)])?;
        // A parent pipeline (with downstream/child pipelines) has no direct jobs —
        // its trigger jobs are under `/bridges`. Fall back to those so it's not empty.
        let has_jobs = serde_json::from_str::<Value>(&jobs)
            .ok()
            .and_then(|v| v.as_array().map(|a| !a.is_empty()))
            .unwrap_or(false);
        if has_jobs {
            Ok(jobs)
        } else {
            crate::backend::run("glab", &["api", &glab_bridges_path(&enc, pipeline_id)]).or(Ok(jobs))
        }
    }

    fn job_log(&self, job_id: &str) -> Result<String> {
        let enc = encode_project(&current_project()?);
        crate::backend::run("glab", &["api", &glab_job_trace_path(&enc, job_id)])
    }

    /// `glab ci trace` streams a job's log in real time (polls log chunks), so it
    /// tails a running job where a single `/trace` snapshot can lag behind.
    fn trace_cmd(&self, job_id: &str) -> Option<(String, Vec<String>)> {
        let mut args = vec!["ci".into(), "trace".into(), job_id.into()];
        if let Some(repo) = crate::backend::repo_override() {
            args.push("-R".into());
            args.push(repo);
        }
        Some(("glab".into(), args))
    }

    fn job_act(&self, action: crate::backend::JobAction, job_id: &str) -> Result<()> {
        let enc = encode_project(&current_project()?);
        let path = glab_job_act_path(&enc, job_id, action);
        crate::backend::run("glab", &["api", "--method", "POST", &path])?;
        Ok(())
    }

    fn repos(&self) -> Result<Vec<String>> {
        let out = crate::backend::run(
            "glab",
            &["api", "projects?membership=true&per_page=100&order_by=last_activity_at"],
        )?;
        Ok(parse_repos_glab(&out))
    }

    fn create_mr(&self, mr: &NewMr) -> Result<String> {
        let project = current_project()?;
        // The API needs both branches spelled out; the form's blanks mean
        // "the branch I'm on" and "wherever this project merges by default".
        let source = if mr.source.is_empty() {
            crate::backend::current_branch().context(
                "no source branch — fill in the Source branch field (there's no checkout here)",
            )?
        } else {
            mr.source.clone()
        };
        let target = if mr.target.is_empty() { default_branch(&project)? } else { mr.target.clone() };
        let args = glab_mr_api_args(&project, &source, &target, mr);
        let argv: Vec<&str> = args.iter().map(String::as_str).collect();
        Ok(crate::backend::created_url(&glab_run(&argv)?))
    }

    fn review_comment(
        &self,
        id: &str,
        path: &str,
        new_line: Option<u32>,
        old_line: Option<u32>,
        body: &str,
        raw: &Value,
    ) -> Result<()> {
        let project = current_project()?;
        let enc = encode_project(&project);
        let diff_refs = raw.get("diff_refs").context(
            "MR has no diff_refs — try refreshing (the MR data may have been fetched before this field was available)",
        )?;
        let base_sha = s(diff_refs, "base_sha");
        let head_sha = s(diff_refs, "head_sha");
        let start_sha = s(diff_refs, "start_sha");
        if base_sha.is_empty() || head_sha.is_empty() || start_sha.is_empty() {
            anyhow::bail!("incomplete diff_refs on this MR — try refreshing");
        }
        let endpoint = format!("projects/{enc}/merge_requests/{id}/discussions");
        let mut args = vec![
            "api".to_string(),
            "--method".into(),
            "POST".into(),
            endpoint,
            "-f".into(), format!("body={body}"),
            "-f".into(), format!("position[position_type]=text"),
            "-f".into(), format!("position[base_sha]={base_sha}"),
            "-f".into(), format!("position[head_sha]={head_sha}"),
            "-f".into(), format!("position[start_sha]={start_sha}"),
            "-f".into(), format!("position[old_path]={path}"),
            "-f".into(), format!("position[new_path]={path}"),
        ];
        if let Some(n) = new_line {
            args.push("-F".into());
            args.push(format!("position[new_line]={n}"));
        }
        if let Some(o) = old_line {
            args.push("-F".into());
            args.push(format!("position[old_line]={o}"));
        }
        let argv: Vec<&str> = args.iter().map(String::as_str).collect();
        glab_run(&argv)?;
        Ok(())
    }

    fn add_member(&self, user: &str, role: &str) -> Result<String> {
        let project = current_project()?;
        let level = crate::backend::access_level(role)
            .with_context(|| format!("unknown role `{role}`"))?;
        // GitLab's members API takes a numeric user id, not a username.
        let id = user_id(user)?;
        let path = format!("projects/{}/members", encode_project(&project));
        let args = owned(&[
            "api",
            "--method",
            "POST",
            &path,
            "-f",
            &format!("user_id={id}"),
            "-f",
            &format!("access_level={level}"),
        ]);
        let argv: Vec<&str> = args.iter().map(String::as_str).collect();
        glab_run(&argv)?;
        Ok(format!("{user} added as {role}"))
    }

    fn create_issue(&self, title: &str, description: &str) -> Result<String> {
        let args = glab_issue_api_args(&current_project()?, title, description);
        let argv: Vec<&str> = args.iter().map(String::as_str).collect();
        Ok(crate::backend::created_url(&glab_run(&argv)?))
    }

    fn create_pipeline(&self, branch: &str) -> Result<String> {
        let project = current_project()?;
        let branch = if branch.is_empty() { default_branch(&project)? } else { branch.to_string() };
        let path = format!("projects/{}/pipeline", encode_project(&project));
        let args = owned(&["api", "--method", "POST", &path, "-f", &format!("ref={branch}")]);
        let argv: Vec<&str> = args.iter().map(String::as_str).collect();
        Ok(crate::backend::created_url(&glab_run(&argv)?))
    }

    fn create_tag(&self, branch: &str, name: &str) -> Result<String> {
        let project = current_project()?;
        let branch = if branch.is_empty() { default_branch(&project)? } else { branch.to_string() };
        let path = format!("projects/{}/repository/tags", encode_project(&project));
        let args = owned(&[
            "api",
            "--method",
            "POST",
            &path,
            "-f",
            &format!("tag_name={name}"),
            "-f",
            &format!("ref={branch}"),
        ]);
        let argv: Vec<&str> = args.iter().map(String::as_str).collect();
        Ok(crate::backend::created_url(&glab_run(&argv)?))
    }

    fn commit_diff(&self, sha: &str) -> Result<String> {
        let enc = encode_project(&current_project()?);
        let out = crate::backend::run("glab", &["api", &format!("projects/{enc}/repository/commits/{sha}/diff")])?;
        Ok(reconstruct_unified(&out))
    }
}

/// GitLab's commit-diff API returns a per-file array without the `diff --git`
/// headers our parser keys on; synthesize them so the unified parser sees files.
fn reconstruct_unified(json: &str) -> String {
    let Ok(Value::Array(files)) = serde_json::from_str::<Value>(json) else {
        return String::new();
    };
    let mut out = String::new();
    for f in &files {
        let old = s(f, "old_path");
        let new = s(f, "new_path");
        out.push_str(&format!("diff --git a/{old} b/{new}\n"));
        out.push_str(&s(f, "diff"));
        if !out.ends_with('\n') {
            out.push('\n');
        }
    }
    out
}

/// Extract `path_with_namespace` strings from a GitLab projects JSON array.
fn parse_repos_glab(json: &str) -> Vec<String> {
    let Ok(Value::Array(arr)) = serde_json::from_str::<Value>(json) else {
        return vec![];
    };
    arr.iter()
        .filter_map(|p| p.get("path_with_namespace").and_then(Value::as_str).map(String::from))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::Tab;
    use chrono::{TimeZone, Utc};

    fn now() -> chrono::DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 7, 30, 12, 0, 0).unwrap()
    }

    #[test]
    fn parses_issues() {
        let json = r#"[
          {"iid":7,"title":"Bug in parser","state":"opened","labels":["bug","ui"],
           "author":{"username":"alice"},"updated_at":"2026-07-30T09:00:00Z",
           "web_url":"https://gitlab.com/o/r/-/issues/7"}
        ]"#;
        let rows = parse(Tab::Issues, json, now()).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, "7");
        assert_eq!(rows[0].cells, vec!["7", "Bug in parser", "bug, ui", "opened", "alice", "3h ago"]);
        assert_eq!(rows[0].web_url, "https://gitlab.com/o/r/-/issues/7");
        // raw JSON is retained for the detail view
        assert_eq!(rows[0].raw["title"], "Bug in parser");
    }

    #[test]
    fn parses_merge_requests_with_branch() {
        let json = r#"[
          {"iid":12,"title":"Wire up parser","state":"opened","labels":[],
           "source_branch":"dev","target_branch":"main",
           "head_pipeline":{"status":"success"},"merge_status":"can_be_merged",
           "author":{"username":"bob"},"updated_at":"2026-07-30T10:00:00Z",
           "web_url":"https://gitlab.com/o/r/-/merge_requests/12"}
        ]"#;
        let rows = parse(Tab::MergeRequests, json, now()).unwrap();
        assert_eq!(rows[0].id, "12");
        assert_eq!(rows[0].cells, vec!["12", "✓", "Wire up parser", "dev → main", "", "opened", "bob", "2h ago"]);
    }

    #[test]
    fn mr_readiness_indicators() {
        let ci_pass: Value = serde_json::json!({"head_pipeline":{"status":"success"},"merge_status":"can_be_merged"});
        assert_eq!(mr_readiness(&ci_pass), "✓");

        let ci_fail: Value = serde_json::json!({"head_pipeline":{"status":"failed"}});
        assert_eq!(mr_readiness(&ci_fail), "✗");

        let running: Value = serde_json::json!({"head_pipeline":{"status":"running"}});
        assert_eq!(mr_readiness(&running), "●");

        let conflict: Value = serde_json::json!({"head_pipeline":{"status":"success"},"merge_status":"cannot_be_merged"});
        assert_eq!(mr_readiness(&conflict), "⚠");

        let approved: Value = serde_json::json!({"head_pipeline":{"status":"success"},"approved_by":[{"user":{"username":"a"}},{"user":{"username":"b"}}]});
        assert_eq!(mr_readiness(&approved), "✓ ↑2");

        let empty: Value = serde_json::json!({});
        assert_eq!(mr_readiness(&empty), "");
    }

    #[test]
    fn every_state_is_requested() {
        // `--all` is what makes closed issues (the reopenable ones) show up
        let args = paged(owned(&["issue", "list", "--all", "--output", "json"]), 1);
        assert!(args.contains(&"--all".to_string()));
        assert!(args.contains(&"--per-page".to_string()));
    }

    #[test]
    fn paging_uses_flags_or_query_params() {
        // raw api paths take query params...
        assert_eq!(
            paged(vec!["api".into(), "projects/1/repository/branches".into()], 2),
            vec!["api", "projects/1/repository/branches?per_page=100&page=2"]
        );
        // ...appended correctly when the path already has a query
        assert_eq!(
            paged(vec!["api".into(), "todos?state=pending".into()], 1),
            vec!["api", "todos?state=pending&per_page=100&page=1"]
        );
        // list subcommands take flags
        assert_eq!(
            paged(owned(&["issue", "list", "--output", "json"]), 3),
            vec!["issue", "list", "--output", "json", "--per-page", "100", "--page", "3"]
        );
    }

    #[test]
    fn parses_members_with_their_role() {
        let json = r#"[
          {"id":7,"username":"alice","name":"Alice A","state":"active","access_level":40},
          {"id":8,"username":"bob","name":"Bob B","state":"blocked","access_level":10}
        ]"#;
        let rows = parse(Tab::Members, json, now()).unwrap();
        assert_eq!(rows[0].id, "alice");
        assert_eq!(rows[0].cells, vec!["alice", "Alice A", "Maintainer", "active"]);
        assert_eq!(rows[1].cells, vec!["bob", "Bob B", "Guest", "blocked"]);
    }

    #[test]
    fn create_goes_through_the_api_not_the_git_aware_subcommand() {
        let mr = NewMr {
            source: "feature/x".into(),
            target: "main".into(),
            title: "Add x".into(),
            description: "why x".into(),
        };
        // nested groups are encoded, so this works on any instance layout
        assert_eq!(
            glab_mr_api_args("group/sub/proj", "feature/x", "main", &mr),
            vec![
                "api", "--method", "POST", "projects/group%2Fsub%2Fproj/merge_requests",
                "-f", "source_branch=feature/x",
                "-f", "target_branch=main",
                "-f", "title=Add x",
                "-f", "description=why x",
            ]
        );
        assert_eq!(
            glab_issue_api_args("o/r", "Broken", "steps"),
            vec!["api", "--method", "POST", "projects/o%2Fr/issues", "-f", "title=Broken", "-f", "description=steps"]
        );
    }

    #[test]
    fn values_are_passed_through_literally() {
        // spaces, newlines, '=' and a leading '@' must survive as typed
        let mr = NewMr {
            title: "fix: a=b @ 50% off".into(),
            description: "line one\nline two".into(),
            ..Default::default()
        };
        let args = glab_mr_api_args("o/r", "s", "t", &mr);
        assert!(args.contains(&"title=fix: a=b @ 50% off".to_string()));
        assert!(args.contains(&"description=line one\nline two".to_string()));
    }

    #[test]
    fn parse_orders_rows_newest_first() {
        let json = r#"[
          {"iid":1,"title":"old","updated_at":"2026-07-01T09:00:00Z"},
          {"iid":3,"title":"newest","updated_at":"2026-07-30T09:00:00Z"},
          {"iid":2,"title":"middle","updated_at":"2026-07-20T09:00:00Z"}
        ]"#;
        let rows = parse(Tab::Issues, json, now()).unwrap();
        assert_eq!(rows.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(), ["3", "2", "1"]);
    }

    #[test]
    fn missing_fields_degrade_to_empty() {
        let rows = parse(Tab::Issues, r#"[{}]"#, now()).unwrap();
        assert_eq!(rows[0].id, "");
        assert_eq!(rows[0].cells, vec!["", "", "", "", "", ""]); // an unlabeled issue leaves the column blank
        assert_eq!(rows[0].web_url, "");
    }

    #[test]
    fn non_array_is_error() {
        assert!(parse(Tab::Issues, r#"{"message":"404"}"#, now()).is_err());
    }

    #[test]
    fn project_path_parsing() {
        let deep = "innovate-tech/jelajah/apollo/apollo-frontend/mst-enduser";
        assert_eq!(
            project_path_from_url(&format!("git@gitlab.innovatetech.io:{deep}.git")).as_deref(),
            Some(deep)
        );
        assert_eq!(
            project_path_from_url(&format!("https://gitlab.innovatetech.io/{deep}.git")).as_deref(),
            Some(deep)
        );
        assert_eq!(
            project_path_from_url("ssh://git@gitlab.innovatetech.io:22/o/r").as_deref(),
            Some("o/r")
        );
        assert_eq!(
            project_path_from_url("https://host:8080/o/r").as_deref(),
            Some("o/r")
        );
        assert_eq!(project_path_from_url("not-a-url").as_deref(), None);
    }

    #[test]
    fn act_args_mapping() {
        use crate::backend::Action::*;
        assert_eq!(
            glab_act_args(MrMerge, "12"),
            Some(vec!["mr".to_string(), "merge".into(), "12".into(), "--yes".into(), "--auto-merge=false".into()])
        );
        assert_eq!(glab_act_args(MrApprove, "12"), Some(vec!["mr".to_string(), "approve".into(), "12".into()]));
        assert_eq!(glab_act_args(IssueClose, "7"), Some(vec!["issue".to_string(), "close".into(), "7".into()]));
        assert_eq!(glab_act_args(MrReopen, "12"), Some(vec!["mr".to_string(), "reopen".into(), "12".into()]));
        assert_eq!(glab_act_args(IssueReopen, "7"), Some(vec!["issue".to_string(), "reopen".into(), "7".into()]));
        assert_eq!(glab_act_args(PipelineCancel, "99"), Some(vec!["ci".to_string(), "cancel".into(), "pipeline".into(), "99".into()]));
        assert_eq!(glab_act_args(PipelineRetry, "99"), None);
    }

    #[test]
    fn retry_uses_api_path() {
        assert_eq!(encode_project("g/sub/repo"), "g%2Fsub%2Frepo");
        assert_eq!(glab_retry_path("g/sub/repo", "99"), "projects/g%2Fsub%2Frepo/pipelines/99/retry");
    }

    #[test]
    fn comment_args_mapping() {
        assert_eq!(glab_comment_args(Tab::Issues, "7", "hi"), vec!["issue", "note", "7", "-m", "hi"]);
        assert_eq!(glab_comment_args(Tab::MergeRequests, "12", "lgtm"), vec!["mr", "note", "12", "-m", "lgtm"]);
    }

    #[test]
    fn diff_args_mapping() {
        assert_eq!(glab_diff_args("12"), vec!["mr", "diff", "12"]);
    }

    #[test]
    fn comments_path_mapping() {
        assert_eq!(glab_comments_path(Tab::Issues, "g%2Fr", "7"), "projects/g%2Fr/issues/7/notes");
        assert_eq!(glab_comments_path(Tab::MergeRequests, "g%2Fr", "12"), "projects/g%2Fr/merge_requests/12/notes");
    }

    #[test]
    fn parses_tags() {
        let json = r#"[{"name":"v1.2.0","message":"rel","commit":{"short_id":"abc123","title":"bump","author_name":"alice"}}]"#;
        let rows = parse(Tab::Tags, json, now()).unwrap();
        assert_eq!(rows[0].id, "v1.2.0");
        assert_eq!(rows[0].cells, vec!["v1.2.0", "abc123", "alice", "bump"]);
    }

    #[test]
    fn parses_branches_and_commits() {
        let json = r#"[{"name":"dev","protected":false,
          "commit":{"short_id":"abc123","author_name":"Alice A"}}]"#;
        let b = parse(Tab::Branches, json, now()).unwrap();
        // the last committer stands in for "who owns this branch"
        assert_eq!(b[0].cells, vec!["dev", "Alice A", "", "abc123"]);
        let c = parse(Tab::Commits, r#"[{"id":"fullsha0000","short_id":"fulls","title":"init","author_name":"al","created_at":"2026-07-30T11:30:00Z"}]"#, now()).unwrap();
        assert_eq!(c[0].id, "fullsha0000");
        assert_eq!(c[0].cells[0], "fulls");
    }

    #[test]
    fn reconstructs_unified_diff() {
        let json = r#"[{"old_path":"a.rs","new_path":"a.rs","diff":"@@ -1 +1 @@\n-x\n+y\n"}]"#;
        let u = reconstruct_unified(json);
        assert!(u.starts_with("diff --git a/a.rs b/a.rs\n"));
        assert!(u.contains("@@ -1 +1 @@"));
        assert!(reconstruct_unified("{}").is_empty());
    }

    #[test]
    fn parses_repo_list() {
        let json = r#"[{"path_with_namespace":"grp/a"},{"path_with_namespace":"grp/sub/b"}]"#;
        assert_eq!(parse_repos_glab(json), vec!["grp/a", "grp/sub/b"]);
        assert!(parse_repos_glab("{}").is_empty());
    }

    #[test]
    fn job_path_mapping() {
        use crate::backend::JobAction::*;
        assert_eq!(glab_jobs_path("g%2Fr", "5"), "projects/g%2Fr/pipelines/5/jobs?per_page=100");
        assert_eq!(glab_bridges_path("g%2Fr", "5"), "projects/g%2Fr/pipelines/5/bridges?per_page=100");
        assert_eq!(glab_job_trace_path("g%2Fr", "88"), "projects/g%2Fr/jobs/88/trace");
        assert_eq!(glab_job_act_path("g%2Fr", "88", Retry), "projects/g%2Fr/jobs/88/retry");
        assert_eq!(glab_job_act_path("g%2Fr", "88", Cancel), "projects/g%2Fr/jobs/88/cancel");
        assert_eq!(glab_job_act_path("g%2Fr", "88", Play), "projects/g%2Fr/jobs/88/play");
    }
}
