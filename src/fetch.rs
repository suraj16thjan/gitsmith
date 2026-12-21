use crate::backend::{Action, Backend, JobAction, Kind, NewMr, Row, Tab};
use std::sync::mpsc::Sender;
use std::sync::Arc;

pub enum Msg {
    Fetched { tab: Tab, page: u32, result: Result<Vec<Row>, String> },
    /// A tab action finished; `Ok` carries what the CLI printed.
    Acted { tab: Tab, action: Action, id: String, result: Result<String, String> },
    Diff { result: Result<String, String> },
    Comments { result: Result<String, String> },
    Jobs { result: Result<String, String> },
    JobLog { result: Result<String, String> },
    /// The trace stream ended (the job finished).
    JobLogDone,
    JobActed { result: Result<(), String> },
    Repos { result: Result<Vec<String>, String> },
    /// Hosts the chosen CLI is configured for, and where that list came from.
    Hosts { kind: Kind, hosts: Vec<String>, origin: String },
    /// A newly opened MR/PR, issue, member, pipeline, or tag: the CLI's output
    /// (its URL) or the failure.
    Created { result: Result<String, String> },
    /// Branch names for the new-MR/pipeline/tag form dropdowns.
    Branches { result: Result<Vec<String>, String> },
    /// Tag names for the pipeline form dropdown (merged into options alongside branches).
    Tags { result: Result<Vec<String>, String> },
    /// An inline review comment was posted (or failed).
    ReviewCommented { result: Result<(), String> },
}

pub fn spawn(backend: Arc<dyn Backend>, tab: Tab, page: u32, tx: Sender<Msg>) {
    std::thread::spawn(move || {
        let result = backend.list(tab, page).map_err(|e| format!("{e:#}"));
        let _ = tx.send(Msg::Fetched { tab, page, result });
    });
}

/// Branch names for the new-MR form's source/target dropdowns.
pub fn spawn_branches(backend: Arc<dyn Backend>, tx: Sender<Msg>) {
    std::thread::spawn(move || {
        let result = backend
            .list(Tab::Branches, 1)
            .map(|rows| rows.into_iter().map(|r| r.id).filter(|b| !b.is_empty()).collect())
            .map_err(|e| format!("{e:#}"));
        let _ = tx.send(Msg::Branches { result });
    });
}

pub fn spawn_tags(backend: Arc<dyn Backend>, tx: Sender<Msg>) {
    std::thread::spawn(move || {
        let result = backend
            .list(Tab::Tags, 1)
            .map(|rows| rows.into_iter().map(|r| r.id).filter(|t| !t.is_empty()).collect())
            .map_err(|e| format!("{e:#}"));
        let _ = tx.send(Msg::Tags { result });
    });
}

pub fn spawn_add_member(backend: Arc<dyn Backend>, user: String, role: String, tx: Sender<Msg>) {
    std::thread::spawn(move || {
        let result = backend.add_member(&user, &role).map_err(|e| format!("{e:#}"));
        let _ = tx.send(Msg::Created { result });
    });
}

pub fn spawn_create_issue(backend: Arc<dyn Backend>, title: String, body: String, tx: Sender<Msg>) {
    std::thread::spawn(move || {
        let result = backend.create_issue(&title, &body).map_err(|e| format!("{e:#}"));
        let _ = tx.send(Msg::Created { result });
    });
}

pub fn spawn_act(backend: Arc<dyn Backend>, tab: Tab, action: Action, id: String, tx: Sender<Msg>) {
    std::thread::spawn(move || {
        let result = backend.act(action, &id).map_err(|e| format!("{e:#}"));
        let _ = tx.send(Msg::Acted { tab, action, id, result });
    });
}

pub fn spawn_diff(backend: Arc<dyn Backend>, tab: Tab, id: String, tx: Sender<Msg>) {
    std::thread::spawn(move || {
        let result = backend.diff(tab, &id).map_err(|e| format!("{e:#}"));
        let _ = tx.send(Msg::Diff { result });
    });
}

pub fn spawn_commit_diff(backend: Arc<dyn Backend>, sha: String, tx: Sender<Msg>) {
    std::thread::spawn(move || {
        let result = backend.commit_diff(&sha).map_err(|e| format!("{e:#}"));
        let _ = tx.send(Msg::Diff { result });
    });
}

pub fn spawn_comments(backend: Arc<dyn Backend>, tab: Tab, id: String, tx: Sender<Msg>) {
    std::thread::spawn(move || {
        let result = backend.comments(tab, &id).map_err(|e| format!("{e:#}"));
        let _ = tx.send(Msg::Comments { result });
    });
}

pub fn spawn_jobs(backend: Arc<dyn Backend>, pipeline_id: String, tx: Sender<Msg>) {
    std::thread::spawn(move || {
        let result = backend.jobs(&pipeline_id).map_err(|e| format!("{e:#}"));
        let _ = tx.send(Msg::Jobs { result });
    });
}

pub fn spawn_job_log(backend: Arc<dyn Backend>, job_id: String, tx: Sender<Msg>) {
    std::thread::spawn(move || {
        let result = backend.job_log(&job_id).map_err(|e| format!("{e:#}"));
        let _ = tx.send(Msg::JobLog { result });
    });
}

/// Stream a job's live trace: when the backend has a streaming command (GitLab's
/// `glab ci trace`), read its stdout as it arrives and forward each chunk; when it
/// doesn't (GitHub), fall back to the one-shot `job_log`. Either way a
/// `JobLogDone` closes the stream.
pub fn spawn_job_trace(backend: Arc<dyn Backend>, job_id: String, tx: Sender<Msg>) {
    std::thread::spawn(move || {
        let Some((prog, args)) = backend.trace_cmd(&job_id) else {
            let result = backend.job_log(&job_id).map_err(|e| format!("{e:#}"));
            let _ = tx.send(Msg::JobLog { result });
            let _ = tx.send(Msg::JobLogDone);
            return;
        };
        stream_trace(&prog, &args, &tx);
    });
}

fn stream_trace(prog: &str, args: &[String], tx: &Sender<Msg>) {
    use std::io::Read;
    use std::process::{Command, Stdio};
    use std::time::Instant;

    let cmd_id = crate::backend::record_cmd(format!("{prog} {}", args.join(" ")));
    let mut cmd = Command::new(prog);
    cmd.args(args).stdout(Stdio::piped()).stderr(Stdio::piped());
    if let Some(host) = crate::backend::host_override() {
        if prog == "glab" {
            cmd.env("GITLAB_HOST", host);
        } else if prog == "gh" {
            cmd.env("GH_HOST", host);
        }
    }
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(_) => {
            crate::backend::mark_cmd(cmd_id, false);
            let _ = tx.send(Msg::JobLog {
                result: Err(format!("failed to run `{prog}` — is it installed and on PATH?")),
            });
            let _ = tx.send(Msg::JobLogDone);
            return;
        }
    };

    // Accumulate the whole trace and re-send it in full (throttled), so the log
    // parses as one document — ANSI colors and `\r` redraws stay faithful across
    // lines instead of being reset per chunk.
    //
    // A reader thread pushes raw byte chunks as they arrive from the pipe; the
    // main loop uses `recv_timeout` so it can flush buffered data to the UI even
    // when the child process pauses (e.g. `glab ci trace` polling the API).
    // Without this, `read_line` would block and data would sit unsent.
    let mut trace = String::new();
    let mut last_send = Instant::now();
    let mut dirty = false;
    if let Some(stdout) = child.stdout.take() {
        let (chunk_tx, chunk_rx) = std::sync::mpsc::channel::<Vec<u8>>();
        std::thread::spawn(move || {
            let mut buf = [0u8; 4096];
            let mut reader = std::io::BufReader::new(stdout);
            loop {
                match Read::read(&mut reader, &mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => { let _ = chunk_tx.send(buf[..n].to_vec()); }
                }
            }
        });
        loop {
            match chunk_rx.recv_timeout(std::time::Duration::from_millis(100)) {
                Ok(data) => {
                    trace.push_str(&String::from_utf8_lossy(&data));
                    while let Ok(more) = chunk_rx.try_recv() {
                        trace.push_str(&String::from_utf8_lossy(&more));
                    }
                    dirty = true;
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            }
            if dirty && last_send.elapsed() >= std::time::Duration::from_millis(250) {
                let _ = tx.send(Msg::JobLog { result: Ok(trace.clone()) });
                last_send = Instant::now();
                dirty = false;
            }
        }
    }

    let status = child.wait();
    let ok = matches!(status, Ok(s) if s.success());
    crate::backend::mark_cmd(cmd_id, ok);
    // A failed run with no output (bad job id, auth) surfaces its stderr as an error.
    if trace.is_empty() && !ok
        && let Some(mut stderr) = child.stderr.take()
    {
        let mut err = String::new();
        let _ = stderr.read_to_string(&mut err);
        let _ = tx.send(Msg::JobLog { result: Err(err.trim().to_string()) });
    } else {
        let _ = tx.send(Msg::JobLog { result: Ok(trace) });
    }
    let _ = tx.send(Msg::JobLogDone);
}

pub fn spawn_job_act(backend: Arc<dyn Backend>, action: JobAction, job_id: String, tx: Sender<Msg>) {
    std::thread::spawn(move || {
        let result = backend.job_act(action, &job_id).map_err(|e| format!("{e:#}"));
        let _ = tx.send(Msg::JobActed { result });
    });
}

pub fn spawn_review_comment(
    backend: Arc<dyn Backend>,
    id: String,
    path: String,
    new_line: Option<u32>,
    old_line: Option<u32>,
    body: String,
    raw: serde_json::Value,
    tx: Sender<Msg>,
) {
    std::thread::spawn(move || {
        let result = backend
            .review_comment(&id, &path, new_line, old_line, &body, &raw)
            .map_err(|e| format!("{e:#}"));
        let _ = tx.send(Msg::ReviewCommented { result });
    });
}

pub fn spawn_create_mr(backend: Arc<dyn Backend>, mr: NewMr, tx: Sender<Msg>) {
    std::thread::spawn(move || {
        let result = backend.create_mr(&mr).map_err(|e| format!("{e:#}"));
        let _ = tx.send(Msg::Created { result });
    });
}

pub fn spawn_create_pipeline(backend: Arc<dyn Backend>, branch: String, tx: Sender<Msg>) {
    std::thread::spawn(move || {
        let result = backend.create_pipeline(&branch).map_err(|e| format!("{e:#}"));
        let _ = tx.send(Msg::Created { result });
    });
}

pub fn spawn_create_tag(backend: Arc<dyn Backend>, branch: String, name: String, tx: Sender<Msg>) {
    std::thread::spawn(move || {
        let result = backend.create_tag(&branch, &name).map_err(|e| format!("{e:#}"));
        let _ = tx.send(Msg::Created { result });
    });
}

/// `auth status` shells out and talks to the host, so it runs off the UI thread.
pub fn spawn_hosts(kind: Kind, tx: Sender<Msg>) {
    std::thread::spawn(move || {
        let found = crate::backend::auth_hosts(kind);
        let _ = tx.send(Msg::Hosts { kind, hosts: found.hosts, origin: found.origin });
    });
}

pub fn spawn_repos(backend: Arc<dyn Backend>, tx: Sender<Msg>) {
    std::thread::spawn(move || {
        let result = backend.repos().map_err(|e| format!("{e:#}"));
        let _ = tx.send(Msg::Repos { result });
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::{Backend, Row, Tab};
    use std::sync::mpsc;

    struct FakeOk;
    impl Backend for FakeOk {
        fn list(&self, _tab: Tab, _page: u32) -> anyhow::Result<Vec<Row>> {
            Ok(vec![Row { id: String::new(), cells: vec!["x".into()], web_url: String::new(), raw: serde_json::Value::Null }])
        }

        fn act(&self, _action: Action, _id: &str) -> anyhow::Result<String> {
            Ok(String::new())
        }

        fn diff(&self, _t: Tab, _id: &str) -> anyhow::Result<String> {
            Ok("diff --git a/x b/x\n".into())
        }

        fn comments(&self, _t: Tab, _id: &str) -> anyhow::Result<String> {
            Ok("[]".into())
        }

        fn jobs(&self, _pid: &str) -> anyhow::Result<String> {
            Ok("[]".into())
        }

        fn job_log(&self, _jid: &str) -> anyhow::Result<String> {
            Ok("log line\n".into())
        }

        fn job_act(&self, _a: JobAction, _jid: &str) -> anyhow::Result<()> {
            Ok(())
        }

        fn repos(&self) -> anyhow::Result<Vec<String>> {
            Ok(vec!["o/a".into(), "o/b".into()])
        }
    }

    struct FakeErr;
    impl Backend for FakeErr {
        fn list(&self, _tab: Tab, _page: u32) -> anyhow::Result<Vec<Row>> {
            anyhow::bail!("boom")
        }

        fn diff(&self, _t: Tab, _id: &str) -> anyhow::Result<String> {
            anyhow::bail!("diff error")
        }
    }

    #[test]
    fn spawn_delivers_fetched_ok() {
        let (tx, rx) = mpsc::channel();
        spawn(Arc::new(FakeOk), Tab::Issues, 1, tx);
        match rx.recv().unwrap() {
            Msg::Fetched { tab, page, result } => {
                assert_eq!(page, 1);
                assert_eq!(tab, Tab::Issues);
                assert_eq!(result.unwrap().len(), 1);
            }
            _ => panic!("expected Fetched"),
        }
    }

    #[test]
    fn spawn_delivers_err_as_string() {
        let (tx, rx) = mpsc::channel();
        spawn(Arc::new(FakeErr), Tab::Runners, 1, tx);
        match rx.recv().unwrap() {
            Msg::Fetched { result, .. } => assert_eq!(result.unwrap_err(), "boom"),
            _ => panic!("expected Fetched"),
        }
    }

    #[test]
    fn spawn_act_delivers_acted() {
        let (tx, rx) = mpsc::channel();
        spawn_act(Arc::new(FakeOk), Tab::MergeRequests, crate::backend::Action::MrApprove, "1".into(), tx);
        match rx.recv().unwrap() {
            Msg::Acted { tab, result, .. } => {
                assert_eq!(tab, Tab::MergeRequests);
                assert!(result.is_ok());
            }
            _ => panic!("expected Acted"),
        }
    }

    #[test]
    fn spawn_diff_delivers_diff() {
        let (tx, rx) = mpsc::channel();
        spawn_diff(Arc::new(FakeOk), Tab::MergeRequests, "1".into(), tx);
        match rx.recv().unwrap() {
            Msg::Diff { result } => assert!(result.is_ok()),
            _ => panic!("expected Diff"),
        }
    }

    #[test]
    fn spawn_comments_delivers_comments() {
        let (tx, rx) = mpsc::channel();
        spawn_comments(Arc::new(FakeOk), Tab::Issues, "7".into(), tx);
        match rx.recv().unwrap() {
            Msg::Comments { result } => assert_eq!(result.unwrap(), "[]"),
            _ => panic!("expected Comments"),
        }
    }

    #[test]
    fn spawn_repos_delivers_list() {
        let (tx, rx) = mpsc::channel();
        spawn_repos(Arc::new(FakeOk), tx);
        match rx.recv().unwrap() {
            Msg::Repos { result } => assert_eq!(result.unwrap().len(), 2),
            _ => panic!("expected Repos"),
        }
    }

    #[test]
    fn spawn_jobs_and_log_and_act_deliver() {
        let (tx, rx) = mpsc::channel();
        spawn_jobs(Arc::new(FakeOk), "5".into(), tx.clone());
        assert!(matches!(rx.recv().unwrap(), Msg::Jobs { result } if result.is_ok()));
        spawn_job_log(Arc::new(FakeOk), "88".into(), tx.clone());
        assert!(matches!(rx.recv().unwrap(), Msg::JobLog { result } if result.as_deref() == Ok("log line\n")));
        spawn_job_act(Arc::new(FakeOk), JobAction::Retry, "88".into(), tx);
        assert!(matches!(rx.recv().unwrap(), Msg::JobActed { result } if result.is_ok()));
    }
}
