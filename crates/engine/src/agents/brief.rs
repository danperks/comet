//! The words the engine puts in front of a coordinator: the briefing a fresh
//! harness session starts with, the note after a compaction, the nudge to
//! save memory before one, and the prompt to summarise a finished stretch of
//! work. The briefing and the notes carry the same state block, built from
//! the ledger and inbox rather than from the transcript, so what the
//! coordinator relies on survives whatever the harness's summary drops.

use std::path::Path;

use zeron_proto::agent_ledger::Ledger;
use zeron_proto::agents::{AgentRow, InboxItem};

/// Cap on the state block. Whole lines are kept or dropped, never cut.
const MAX_STATE_CHARS: usize = 4_000;

/// The state block: settings, open tasks, and open questions.
pub fn state_block(agent: &AgentRow, ledger: &Ledger, inbox: &[InboxItem]) -> String {
    let mut lines = vec![
        format!(
            "Autonomy: {}. At most {} workers at once, {} attempts per task.",
            agent.autonomy.label(),
            agent.limits.width,
            agent.limits.attempts_per_task
        ),
        "Tasks:".to_owned(),
    ];
    lines.extend(ledger.summary().lines().map(str::to_owned));
    let open: Vec<&InboxItem> = inbox.iter().filter(|i| i.is_open()).collect();
    if open.is_empty() {
        lines.push("Waiting on the user: nothing.".into());
    } else {
        lines.push("Waiting on the user:".into());
        for item in open {
            lines.push(format!("- {}", first_line(&item.question)));
        }
    }
    bounded_lines(lines, MAX_STATE_CHARS)
}

/// The first message of a refreshed coordinator: a new empty chat that still
/// has the home folder. The engine briefing names the new chat; this note
/// names the one to read.
pub fn refresh_note(name: &str, previous_chat_id: &str) -> String {
    format!(
        "[Zeron: this coordinator was refreshed.] You are {name} again, in a new chat with an \
         empty transcript. Your home folder, ledger, memory, and directives are unchanged. \
         Before you do anything else, read the previous coordinator chat with read_chat on chat \
         {previous_chat_id}. Then continue from where that chat left off. Do not redo finished work."
    )
}

/// The first prompt of every fresh harness session.
pub fn briefing(agent: &AgentRow, home: &Path, state: &str) -> String {
    format!(
        "[Zeron Agent briefing]\n\
         You are {name}, a Zeron Agent: a long-running coordinator. This chat (id {chat}) runs in \
         your home folder, {home}. Your standing instructions are in AGENTS.md there; read it now \
         if you have not, then MEMORY.md and directives.md.\n\n\
         Core rules: delegate code work to workers (start_worker) and never edit the projects \
         yourself; verify before you call anything done (verify_task); Zeron records the \
         user's messages in directives.md, so read it and do not copy them in yourself; do not \
         summarise finished work while any task is running or pending — Zeron tells you when \
         none is, and that is when you write the one summary; when you have nothing to do, end \
         your turn — worker replies and the user's messages wake you.\n\n\
         Current state, from Zeron:\n{state}\n\n\
         Earlier conversation in this chat is readable with read_chat on chat {chat}.",
        name = agent.name,
        chat = agent.chat_id,
        home = home.display(),
    )
}

/// After the harness compacted the coordinator's context.
pub fn recovery_note(agent: &AgentRow, state: &str) -> String {
    format!(
        "[Zeron: your context was just compacted.] You are {name}, coordinating from your home \
         folder. Re-read MEMORY.md and directives.md before acting on anything you no longer \
         remember in detail; read_chat on chat {chat} has the full earlier conversation.\n\n\
         Current state, from Zeron:\n{state}",
        name = agent.name,
        chat = agent.chat_id,
    )
}

/// How [`summary_note`] opens. The standing instructions name it.
pub const SUMMARY_OPENER: &str = "[Zeron: no task is running or pending.]";

/// When a stretch of work is over: the one prompt to summarise it.
pub fn summary_note(state: &str) -> String {
    format!(
        "{SUMMARY_OPENER} If the work needs a follow-up, create those tasks and start their \
         workers instead of summarising: Zeron tells you again when they are finished. If you \
         are waiting on a chat you started outside the ledger, end your turn and write the \
         summary when its reply has come. Otherwise write the user the one short summary now: \
         each task, its branch, the evidence, and what needs their decision, naming any task in \
         review or blocked. If your last message already is that summary, do not repeat it. \
         Then end your turn. Do not archive or close this chat: the user sends more work here.\n\n\
         Current state, from Zeron:\n{state}"
    )
}

/// Before the harness compacts: one chance to write things down.
pub fn save_note(percent: u32) -> String {
    format!(
        "[Zeron: your context is {percent}% full and will be compacted soon.] Before going on, \
         save anything you would not want to lose: durable facts to topics/ (and list them in \
         MEMORY.md), plans to scratch/. The user's messages are already in directives.md: Zeron \
         writes them. Then carry on with what you were doing, or end your turn if there is \
         nothing to do."
    )
}

fn first_line(text: &str) -> String {
    let line = text.lines().next().unwrap_or_default().trim();
    if line.chars().count() > 200 {
        format!("{}…", line.chars().take(200).collect::<String>())
    } else {
        line.to_owned()
    }
}

/// Keep whole lines up to `max` characters, saying how many were dropped.
fn bounded_lines(lines: Vec<String>, max: usize) -> String {
    let mut out = String::new();
    let total = lines.len();
    for (index, line) in lines.into_iter().enumerate() {
        if out.len() + line.len() + 1 > max {
            out.push_str(&format!(
                "… {} more line(s): see task_list / agent_status",
                total - index
            ));
            break;
        }
        out.push_str(&line);
        out.push('\n');
    }
    out.trim_end().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use zeron_proto::agent_ledger::LedgerOp;
    use zeron_proto::agents::{AgentLimits, AgentState, Autonomy};
    use zeron_proto::{ChatConfig, HarnessId, SandboxLevel};

    fn agent() -> AgentRow {
        AgentRow {
            id: "agent-1".into(),
            name: "Release Train".into(),
            icon: None,
            tint: None,
            device_id: "dev".into(),
            space_ids: Vec::new(),
            chat_id: "chat-1".into(),
            coordinator: ChatConfig {
                harness: HarnessId::Mock,
                model: None,
                reasoning: None,
                model_options: Default::default(),
                sandbox: SandboxLevel::WorkspaceWrite,
                access: Default::default(),
                plan: false,
            },
            worker_defaults: None,
            autonomy: Autonomy::Pragmatic,
            limits: AgentLimits::default(),
            connectors: Vec::new(),
            state: AgentState::Active,
            open_questions: 0,
            home: None,
            previous_chat_ids: Vec::new(),
            created_at: Utc::now(),
        }
    }

    #[test]
    fn the_state_block_carries_tasks_and_questions_whole() {
        let mut ledger = Ledger::default();
        for n in 0..300 {
            ledger
                .apply(
                    LedgerOp::Create {
                        title: format!("task number {n} with a reasonably long title"),
                        brief: String::new(),
                        acceptance: String::new(),
                        check: None,
                        space_id: None,
                        depends_on: Vec::new(),
                        owned_paths: Vec::new(),
                    },
                    3,
                    Utc::now(),
                )
                .unwrap();
        }
        let inbox = vec![InboxItem {
            id: "q1".into(),
            question: "Merge t-1?\nIt touches the schema.".into(),
            options: vec!["Merge".into(), "Wait".into()],
            task_id: None,
            created_at: Utc::now(),
            answered_at: None,
            answer: None,
            superseded: None,
        }];
        let state = state_block(&agent(), &ledger, &inbox);
        assert!(state.len() <= MAX_STATE_CHARS + 80, "{}", state.len());
        assert!(state.contains("Autonomy: Pragmatic"), "{state}");
        assert!(state.contains("t-1 [Pending]"), "{state}");
        assert!(state.contains("more line(s)"), "{state}");
        for line in state.lines() {
            assert!(
                !line.ends_with("reasonably lo"),
                "lines are never cut: {line}"
            );
        }
        let briefing = briefing(&agent(), Path::new("/store/agents/agent-1"), &state);
        assert!(briefing.starts_with("[Zeron Agent briefing]"));
        assert!(briefing.contains("read_chat on chat chat-1"));
    }

    #[test]
    fn the_coordinator_is_told_zeron_records_directives() {
        let briefing = briefing(&agent(), Path::new("/store/agents/agent-1"), "Tasks: none");
        assert!(
            briefing.contains("Zeron records the user's messages in directives.md"),
            "{briefing}"
        );
        let save = save_note(80);
        assert!(save.contains("already in directives.md"), "{save}");
        for text in [briefing.as_str(), save.as_str()] {
            assert!(!text.contains("instructions verbatim in directives.md"), "{text}");
            assert!(!text.contains("instructions to directives.md"), "{text}");
        }
    }

    #[test]
    fn the_summary_prompt_is_zerons_and_keeps_the_chat_open() {
        let note = summary_note("Tasks:\n- t-2 [Review] docs");
        assert!(note.starts_with("[Zeron: no task is running or pending.]"), "{note}");
        assert!(note.contains("write the user the one short summary now"), "{note}");
        assert!(note.contains("naming any task in review or blocked"), "{note}");
        assert!(note.contains("instead of summarising"), "{note}");
        assert!(note.contains("do not repeat it"), "{note}");
        assert!(note.contains("Do not archive or close this chat"), "{note}");
        assert!(note.ends_with("- t-2 [Review] docs"), "{note}");
        let briefing = briefing(&agent(), Path::new("/store/agents/agent-1"), "Tasks: none");
        assert!(
            briefing.contains("do not summarise finished work while any task is running or pending"),
            "{briefing}"
        );
    }

    #[test]
    fn a_refresh_note_names_the_previous_chat() {
        let note = refresh_note("Release Train", "chat-old");
        assert!(note.starts_with("[Zeron: this coordinator was refreshed.]"));
        assert!(note.contains("You are Release Train again"), "{note}");
        assert!(note.contains("read_chat on chat chat-old"), "{note}");
        assert!(note.contains("Do not redo finished work."), "{note}");
    }
}
