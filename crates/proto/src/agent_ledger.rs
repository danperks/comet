//! An Agent's task ledger: the durable plan the coordinator works through.
//!
//! The engine owns the ledger (it lives in the Agent's home folder on the
//! host), so the Board can draw it and the engine can enforce limits —
//! attempts per task, dependencies, concurrent workers — without trusting the
//! model. The coordinator edits it through [`LedgerOp`]s; every rule is here,
//! pure, so the engine, `zeron mcp` and the UI agree.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// Where a task stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TaskStatus {
    /// Waiting on dependencies (or not yet started).
    #[default]
    Pending,
    /// A worker is on it.
    Running,
    /// The worker reported; the acceptance check is running or being read.
    Verifying,
    /// Checked; waiting for review or a human decision.
    Review,
    /// Out of attempts or stuck on something outside the Agent's reach.
    Blocked,
    Done,
    Cancelled,
}

impl TaskStatus {
    /// The task needs no more work.
    pub fn is_closed(self) -> bool {
        matches!(self, Self::Done | Self::Cancelled)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Pending => "Pending",
            Self::Running => "Running",
            Self::Verifying => "Verifying",
            Self::Review => "Review",
            Self::Blocked => "Blocked",
            Self::Done => "Done",
            Self::Cancelled => "Cancelled",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "pending" | "todo" => Some(Self::Pending),
            "running" | "in_progress" | "inprogress" => Some(Self::Running),
            "verifying" => Some(Self::Verifying),
            "review" => Some(Self::Review),
            "blocked" => Some(Self::Blocked),
            "done" | "complete" | "completed" => Some(Self::Done),
            "cancelled" | "canceled" => Some(Self::Cancelled),
            _ => None,
        }
    }
}

/// The result of running a task's acceptance check in a worker's checkout.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckResult {
    pub command: String,
    /// Where it ran (the worker's worktree).
    pub cwd: String,
    /// `None` when it timed out or could not start.
    pub exit_code: Option<i32>,
    pub passed: bool,
    /// The end of its output.
    pub tail: String,
    pub ran_at: DateTime<Utc>,
    pub duration_ms: u64,
}

/// One worker's go at a task.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Attempt {
    pub chat_id: String,
    pub started_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<DateTime<Utc>>,
    /// The coordinator's verdict, in a line.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check: Option<CheckResult>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Task {
    /// `t-1`, `t-2`, …: short enough for the coordinator to type.
    pub id: String,
    pub title: String,
    /// What to do and why: the heart of the worker's brief.
    #[serde(default)]
    pub brief: String,
    /// How "done" is judged, in prose.
    #[serde(default)]
    pub acceptance: String,
    /// A command that proves it (run in the worker's checkout by the engine,
    /// not by the worker).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check: Option<String>,
    /// The project the work happens in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub space_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub depends_on: Vec<String>,
    /// Paths the task expects to change; overlap between running tasks is
    /// flagged (each has its own worktree, but the merges meet).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub owned_paths: Vec<String>,
    #[serde(default)]
    pub status: TaskStatus,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attempts: Vec<Attempt>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub notes: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr_url: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl Task {
    /// The attempt in progress, if any.
    pub fn live_attempt(&self) -> Option<&Attempt> {
        self.attempts.last().filter(|a| a.ended_at.is_none())
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Ledger {
    #[serde(default)]
    pub tasks: Vec<Task>,
    #[serde(default)]
    pub next_id: u32,
}

/// An edit the coordinator (or the user, from the Board) makes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "camelCase")]
pub enum LedgerOp {
    #[serde(rename_all = "camelCase")]
    Create {
        title: String,
        #[serde(default)]
        brief: String,
        #[serde(default)]
        acceptance: String,
        #[serde(default)]
        check: Option<String>,
        #[serde(default)]
        space_id: Option<String>,
        #[serde(default)]
        depends_on: Vec<String>,
        #[serde(default)]
        owned_paths: Vec<String>,
    },
    #[serde(rename_all = "camelCase")]
    Update {
        id: String,
        #[serde(default)]
        title: Option<String>,
        #[serde(default)]
        brief: Option<String>,
        #[serde(default)]
        acceptance: Option<String>,
        /// `Some("")` clears the check.
        #[serde(default)]
        check: Option<String>,
        #[serde(default)]
        depends_on: Option<Vec<String>>,
        #[serde(default)]
        owned_paths: Option<Vec<String>>,
        #[serde(default)]
        status: Option<TaskStatus>,
        #[serde(default)]
        notes: Option<String>,
        #[serde(default)]
        pr_url: Option<String>,
    },
    /// A worker started on the task.
    #[serde(rename_all = "camelCase")]
    StartAttempt { id: String, chat_id: String },
    /// The coordinator judged the live attempt. `status` is where the task
    /// goes next (done, blocked, back to pending for another attempt, …).
    #[serde(rename_all = "camelCase")]
    FinishAttempt {
        id: String,
        status: TaskStatus,
        #[serde(default)]
        outcome: Option<String>,
    },
    /// The engine ran the acceptance check on the live (or last) attempt.
    #[serde(rename_all = "camelCase")]
    RecordCheck { id: String, check: CheckResult },
}

/// What applying an op did, for the reply and the journal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Applied {
    pub task_id: String,
    pub summary: String,
}

pub const MAX_TASKS: usize = 500;
pub const MAX_TITLE_CHARS: usize = 120;
pub const MAX_TEXT_CHARS: usize = 8_000;

impl Ledger {
    pub fn task(&self, id: &str) -> Option<&Task> {
        self.tasks.iter().find(|t| t.id == id)
    }

    fn task_mut(&mut self, id: &str) -> Result<&mut Task, String> {
        self.tasks
            .iter_mut()
            .find(|t| t.id == id)
            .ok_or_else(|| format!("no task {id} (task_list shows them)"))
    }

    /// Every dependency is done.
    pub fn deps_done(&self, task: &Task) -> bool {
        task.depends_on
            .iter()
            .all(|dep| self.task(dep).is_some_and(|d| d.status == TaskStatus::Done))
    }

    /// Pending tasks whose dependencies are done: what can start now.
    pub fn ready(&self) -> Vec<&Task> {
        self.tasks
            .iter()
            .filter(|t| t.status == TaskStatus::Pending && self.deps_done(t))
            .collect()
    }

    pub fn running(&self) -> Vec<&Task> {
        self.tasks
            .iter()
            .filter(|t| t.status == TaskStatus::Running)
            .collect()
    }

    /// Running tasks whose owned paths overlap `task`'s.
    pub fn overlaps(&self, task: &Task) -> Vec<String> {
        self.running()
            .into_iter()
            .filter(|other| other.id != task.id)
            .filter(|other| {
                other.owned_paths.iter().any(|a| {
                    task.owned_paths
                        .iter()
                        .any(|b| a.starts_with(b.as_str()) || b.starts_with(a.as_str()))
                })
            })
            .map(|other| other.id.clone())
            .collect()
    }

    /// Apply `op` at `now`. `attempts_per_task` caps attempts: a failed
    /// attempt past the cap blocks the task instead of sending it back.
    pub fn apply(
        &mut self,
        op: LedgerOp,
        attempts_per_task: u32,
        now: DateTime<Utc>,
    ) -> Result<Applied, String> {
        match op {
            LedgerOp::Create {
                title,
                brief,
                acceptance,
                check,
                space_id,
                depends_on,
                owned_paths,
            } => {
                if self.tasks.len() >= MAX_TASKS {
                    return Err(format!("the ledger holds at most {MAX_TASKS} tasks"));
                }
                let title = bounded("title", &title, MAX_TITLE_CHARS)?;
                if title.is_empty() {
                    return Err("title is empty".into());
                }
                self.next_id += 1;
                let id = format!("t-{}", self.next_id);
                self.check_deps(&id, &depends_on)?;
                self.tasks.push(Task {
                    id: id.clone(),
                    title: title.clone(),
                    brief: bounded("brief", &brief, MAX_TEXT_CHARS)?,
                    acceptance: bounded("acceptance", &acceptance, MAX_TEXT_CHARS)?,
                    check: check.map(|c| c.trim().to_owned()).filter(|c| !c.is_empty()),
                    space_id: space_id.filter(|s| !s.trim().is_empty()),
                    depends_on,
                    owned_paths,
                    status: TaskStatus::Pending,
                    attempts: Vec::new(),
                    notes: String::new(),
                    pr_url: None,
                    created_at: now,
                    updated_at: now,
                });
                Ok(Applied {
                    task_id: id.clone(),
                    summary: format!("created {id}: {title}"),
                })
            }
            LedgerOp::Update {
                id,
                title,
                brief,
                acceptance,
                check,
                depends_on,
                owned_paths,
                status,
                notes,
                pr_url,
            } => {
                if let Some(deps) = &depends_on {
                    self.check_deps(&id, deps)?;
                }
                let task = self.task_mut(&id)?;
                let mut changed = Vec::new();
                if let Some(title) = title {
                    task.title = bounded("title", &title, MAX_TITLE_CHARS)?;
                    changed.push("title");
                }
                if let Some(brief) = brief {
                    task.brief = bounded("brief", &brief, MAX_TEXT_CHARS)?;
                    changed.push("brief");
                }
                if let Some(acceptance) = acceptance {
                    task.acceptance = bounded("acceptance", &acceptance, MAX_TEXT_CHARS)?;
                    changed.push("acceptance");
                }
                if let Some(check) = check {
                    let check = check.trim().to_owned();
                    task.check = (!check.is_empty()).then_some(check);
                    changed.push("check");
                }
                if let Some(deps) = depends_on {
                    task.depends_on = deps;
                    changed.push("dependencies");
                }
                if let Some(paths) = owned_paths {
                    task.owned_paths = paths;
                    changed.push("owned paths");
                }
                if let Some(notes) = notes {
                    task.notes = bounded("notes", &notes, MAX_TEXT_CHARS)?;
                    changed.push("notes");
                }
                if let Some(url) = pr_url {
                    let url = url.trim().to_owned();
                    task.pr_url = (!url.is_empty()).then_some(url);
                    changed.push("PR");
                }
                if let Some(status) = status {
                    if status == TaskStatus::Running && task.live_attempt().is_none() {
                        return Err(
                            "a task is running only while a worker is on it; use start_worker"
                                .into(),
                        );
                    }
                    task.status = status;
                    changed.push(status.label());
                }
                task.updated_at = now;
                Ok(Applied {
                    task_id: id.clone(),
                    summary: format!("updated {id}: {}", changed.join(", ")),
                })
            }
            LedgerOp::StartAttempt { id, chat_id } => {
                let ready = {
                    let task = self.task(&id).ok_or_else(|| format!("no task {id}"))?;
                    self.deps_done(task)
                };
                let task = self.task_mut(&id)?;
                if task.status.is_closed() {
                    return Err(format!("{id} is {}", task.status.label().to_lowercase()));
                }
                if task.live_attempt().is_some() {
                    return Err(format!(
                        "{id} already has a worker on it; finish that attempt first"
                    ));
                }
                if !ready {
                    return Err(format!("{id} depends on tasks that are not done yet"));
                }
                if task.attempts.len() as u32 >= attempts_per_task {
                    return Err(format!(
                        "{id} has used all {attempts_per_task} attempts; rethink it, split it, or ask the user"
                    ));
                }
                task.attempts.push(Attempt {
                    chat_id: chat_id.clone(),
                    started_at: now,
                    ended_at: None,
                    outcome: None,
                    check: None,
                });
                task.status = TaskStatus::Running;
                task.updated_at = now;
                Ok(Applied {
                    task_id: id.clone(),
                    summary: format!(
                        "{id}: attempt {} started in chat {chat_id}",
                        task.attempts.len()
                    ),
                })
            }
            LedgerOp::FinishAttempt {
                id,
                status,
                outcome,
            } => {
                let task = self.task_mut(&id)?;
                let used = task.attempts.len() as u32;
                let Some(attempt) = task.attempts.last_mut().filter(|a| a.ended_at.is_none())
                else {
                    return Err(format!("{id} has no worker on it"));
                };
                attempt.ended_at = Some(now);
                attempt.outcome = outcome
                    .map(|o| o.trim().to_owned())
                    .filter(|o| !o.is_empty());
                // Sent back for another go with none left: blocked, not lost.
                let status = if status == TaskStatus::Pending && used >= attempts_per_task {
                    TaskStatus::Blocked
                } else if status == TaskStatus::Running {
                    return Err("finish_task ends the attempt: pick done, review, blocked, pending (try again) or cancelled".into());
                } else {
                    status
                };
                task.status = status;
                task.updated_at = now;
                Ok(Applied {
                    task_id: id.clone(),
                    summary: format!(
                        "{id}: attempt {used} finished, now {}",
                        status.label().to_lowercase()
                    ),
                })
            }
            LedgerOp::RecordCheck { id, check } => {
                let task = self.task_mut(&id)?;
                let passed = check.passed;
                if let Some(attempt) = task.attempts.last_mut() {
                    attempt.check = Some(check);
                }
                task.updated_at = now;
                Ok(Applied {
                    task_id: id.clone(),
                    summary: format!("{id}: check {}", if passed { "passed" } else { "failed" }),
                })
            }
        }
    }

    /// Dependencies must exist and must not loop back to `id`.
    fn check_deps(&self, id: &str, deps: &[String]) -> Result<(), String> {
        for dep in deps {
            if dep == id {
                return Err(format!("{id} cannot depend on itself"));
            }
            if self.task(dep).is_none() {
                return Err(format!("{id} depends on {dep}, which does not exist"));
            }
        }
        // Walk from each dependency; reaching `id` is a cycle.
        let mut stack: Vec<&str> = deps.iter().map(String::as_str).collect();
        let mut seen = std::collections::HashSet::new();
        while let Some(next) = stack.pop() {
            if next == id {
                return Err(format!("that dependency would make a cycle through {id}"));
            }
            if seen.insert(next)
                && let Some(task) = self.task(next)
            {
                stack.extend(task.depends_on.iter().map(String::as_str));
            }
        }
        Ok(())
    }

    /// Counts by status, for summaries.
    pub fn counts(&self) -> Vec<(TaskStatus, usize)> {
        let order = [
            TaskStatus::Running,
            TaskStatus::Verifying,
            TaskStatus::Review,
            TaskStatus::Pending,
            TaskStatus::Blocked,
            TaskStatus::Done,
            TaskStatus::Cancelled,
        ];
        order
            .into_iter()
            .map(|status| {
                (
                    status,
                    self.tasks.iter().filter(|t| t.status == status).count(),
                )
            })
            .filter(|(_, n)| *n > 0)
            .collect()
    }

    /// A compact, whole-or-nothing summary for prompts: every open task with
    /// its status and worker, closed tasks as a count.
    pub fn summary(&self) -> String {
        if self.tasks.is_empty() {
            return "No tasks yet.".into();
        }
        let mut lines = Vec::new();
        for task in self.tasks.iter().filter(|t| !t.status.is_closed()) {
            let mut line = format!("- {} [{}] {}", task.id, task.status.label(), task.title);
            if let Some(attempt) = task.live_attempt() {
                line.push_str(&format!(" — worker chat {}", attempt.chat_id));
            } else if task.status == TaskStatus::Pending && !self.deps_done(task) {
                line.push_str(&format!(" — waits on {}", task.depends_on.join(", ")));
            }
            if !task.attempts.is_empty() {
                line.push_str(&format!(" ({} attempt(s))", task.attempts.len()));
            }
            lines.push(line);
        }
        let closed = self.tasks.iter().filter(|t| t.status.is_closed()).count();
        if closed > 0 {
            lines.push(format!("- {closed} task(s) done or cancelled"));
        }
        lines.join("\n")
    }
}

fn bounded(field: &str, raw: &str, max: usize) -> Result<String, String> {
    let text = raw.trim();
    if text.chars().count() > max {
        return Err(format!("{field} is longer than {max} characters"));
    }
    Ok(text.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn now() -> DateTime<Utc> {
        DateTime::from_timestamp(1_790_000_000, 0).unwrap()
    }

    fn create(ledger: &mut Ledger, title: &str, deps: &[&str]) -> String {
        ledger
            .apply(
                LedgerOp::Create {
                    title: title.into(),
                    brief: String::new(),
                    acceptance: String::new(),
                    check: None,
                    space_id: None,
                    depends_on: deps.iter().map(|d| d.to_string()).collect(),
                    owned_paths: Vec::new(),
                },
                3,
                now(),
            )
            .unwrap()
            .task_id
    }

    #[test]
    fn dependencies_gate_readiness_and_cannot_loop() {
        let mut ledger = Ledger::default();
        let a = create(&mut ledger, "schema", &[]);
        let b = create(&mut ledger, "api", &[&a]);
        assert_eq!((a.as_str(), b.as_str()), ("t-1", "t-2"));
        let ready: Vec<&str> = ledger.ready().iter().map(|t| t.id.as_str()).collect();
        assert_eq!(ready, vec!["t-1"]);
        let err = ledger
            .apply(
                LedgerOp::Update {
                    id: a.clone(),
                    title: None,
                    brief: None,
                    acceptance: None,
                    check: None,
                    depends_on: Some(vec![b.clone()]),
                    owned_paths: None,
                    status: None,
                    notes: None,
                    pr_url: None,
                },
                3,
                now(),
            )
            .unwrap_err();
        assert!(err.contains("cycle"), "{err}");
        assert!(
            ledger
                .apply(
                    LedgerOp::StartAttempt {
                        id: b.clone(),
                        chat_id: "w".into()
                    },
                    3,
                    now()
                )
                .unwrap_err()
                .contains("depends on")
        );
    }

    #[test]
    fn attempts_are_capped_then_the_task_is_blocked() {
        let mut ledger = Ledger::default();
        let id = create(&mut ledger, "flaky", &[]);
        for n in 0..2 {
            ledger
                .apply(
                    LedgerOp::StartAttempt {
                        id: id.clone(),
                        chat_id: format!("w{n}"),
                    },
                    2,
                    now(),
                )
                .unwrap();
            ledger
                .apply(
                    LedgerOp::FinishAttempt {
                        id: id.clone(),
                        status: TaskStatus::Pending,
                        outcome: Some("tests fail".into()),
                    },
                    2,
                    now(),
                )
                .unwrap();
        }
        assert_eq!(ledger.task(&id).unwrap().status, TaskStatus::Blocked);
        let err = ledger
            .apply(
                LedgerOp::StartAttempt {
                    id: id.clone(),
                    chat_id: "w3".into(),
                },
                2,
                now(),
            )
            .unwrap_err();
        assert!(err.contains("all 2 attempts"), "{err}");
    }

    #[test]
    fn one_worker_per_task_and_running_needs_a_worker() {
        let mut ledger = Ledger::default();
        let id = create(&mut ledger, "x", &[]);
        let err = ledger
            .apply(
                LedgerOp::Update {
                    id: id.clone(),
                    title: None,
                    brief: None,
                    acceptance: None,
                    check: None,
                    depends_on: None,
                    owned_paths: None,
                    status: Some(TaskStatus::Running),
                    notes: None,
                    pr_url: None,
                },
                3,
                now(),
            )
            .unwrap_err();
        assert!(err.contains("start_worker"), "{err}");
        let start = |chat: &str| LedgerOp::StartAttempt {
            id: id.clone(),
            chat_id: chat.into(),
        };
        ledger.apply(start("w1"), 3, now()).unwrap();
        assert!(ledger.apply(start("w2"), 3, now()).is_err());
        assert_eq!(
            ledger.task(&id).unwrap().live_attempt().unwrap().chat_id,
            "w1"
        );
    }

    #[test]
    fn overlapping_paths_are_flagged() {
        let mut ledger = Ledger::default();
        for (title, path) in [("a", "crates/engine"), ("b", "crates/engine/src/x.rs")] {
            let id = create(&mut ledger, title, &[]);
            ledger
                .apply(
                    LedgerOp::Update {
                        id: id.clone(),
                        title: None,
                        brief: None,
                        acceptance: None,
                        check: None,
                        depends_on: None,
                        owned_paths: Some(vec![path.into()]),
                        status: None,
                        notes: None,
                        pr_url: None,
                    },
                    3,
                    now(),
                )
                .unwrap();
            ledger
                .apply(
                    LedgerOp::StartAttempt {
                        id,
                        chat_id: title.into(),
                    },
                    3,
                    now(),
                )
                .unwrap();
        }
        let b = ledger.task("t-2").unwrap().clone();
        assert_eq!(ledger.overlaps(&b), vec!["t-1".to_owned()]);
    }

    #[test]
    fn the_summary_lists_open_work_and_counts_the_rest() {
        let mut ledger = Ledger::default();
        let a = create(&mut ledger, "done thing", &[]);
        let b = create(&mut ledger, "next thing", &[&a]);
        ledger
            .apply(
                LedgerOp::Update {
                    id: a.clone(),
                    title: None,
                    brief: None,
                    acceptance: None,
                    check: None,
                    depends_on: None,
                    owned_paths: None,
                    status: Some(TaskStatus::Done),
                    notes: None,
                    pr_url: None,
                },
                3,
                now(),
            )
            .unwrap();
        let summary = ledger.summary();
        assert!(
            summary.contains(&format!("{b} [Pending] next thing")),
            "{summary}"
        );
        assert!(summary.contains("1 task(s) done"), "{summary}");
        assert!(!summary.contains("done thing"), "{summary}");
    }

    #[test]
    fn ops_parse_from_tool_json() {
        let op: LedgerOp = serde_json::from_str(
            r#"{"op":"finishAttempt","id":"t-1","status":"done","outcome":"merged"}"#,
        )
        .unwrap();
        assert!(matches!(
            op,
            LedgerOp::FinishAttempt {
                status: TaskStatus::Done,
                ..
            }
        ));
        assert_eq!(TaskStatus::parse("In_Progress"), Some(TaskStatus::Running));
    }
}
