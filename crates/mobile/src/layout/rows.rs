//! Transcript entries → rows. One row per top-level markdown block, user
//! message, tool group, chip or image (desktop's `rows_for_entry` model), with
//! stable keys (`{msg}#{part}.{block}`, `{msg}#g{n}`) so rows survive reparses
//! and optimistic sends swap to host echoes without flicker.
//!
//! Everything here is width-independent: [`RowCore`]s hold prepared text and
//! are rebuilt only when their source changes. Heights at a width are the
//! frame's job.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use zeron_doc::parts::MessagePart;
use zeron_doc::parts::MessageStatus;
use zeron_client::workspace::WorkspaceSnapshot;
use zeron_doc::schema::{MessageRole, SessionMessageEntry};
use zeron_markdown::parser::{IncrementalParser, TopBlock};
use zeron_proto::agents::{InboxItem, PromptCard, prompt_card};
use zeron_proto::pr::PrRef;
use zeron_text::WhiteSpace;

use crate::client_ffi::TranscriptDensity;

use super::display::{ColorRole, DisplayBuilder, FadeEdge, TextRun, WidgetKind};
use super::file_icons::file_icon_asset;
use super::markdown::{Ctx, PBlock, PText, Px, place, place_text, prepare_block, prepare_plain};
use super::style::{Family, TYPE, Weight};
use super::tools::{ThoughtState, ToolGroup, place_tools};

mod agent_line;

/// Row kinds the painter may style differently (e.g. context menus).
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum RowKind {
    Markdown,
    User,
    Tools,
    Chip,
    Notice,
    Image,
    Working,
    Visual,
}

/// A user message awaiting its host echo (client-minted id = the echo's id).
#[derive(Debug, Clone, PartialEq)]
pub struct PendingUser {
    pub id: String,
    pub text: String,
}

/// What the row builder reads from a session snapshot.
#[derive(Debug, Clone, Default)]
pub struct TranscriptInput {
    pub entries: Vec<Arc<SessionMessageEntry>>,
    pub pending: Vec<PendingUser>,
    /// A turn is running (drives the tail working indicator).
    pub working: bool,
    pub working_since_ms: Option<i64>,
    pub streaming: bool,
    /// The chats this workspace lists, for an agent message's sender: its
    /// live title and provider, and whether it opens.
    pub workspace: Option<Arc<zeron_client::workspace::WorkspaceSnapshot>>,
}

/// The link an agent message's sender caption opens: that chat.
pub const OPEN_CHAT_SCHEME: &str = "zeron-chat";

pub(crate) fn row_key(id: &str) -> u64 {
    // FNV-1a: stable across launches so platform caches may persist keys.
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in id.as_bytes() {
        h ^= *b as u64;
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

static VERSION: AtomicU64 = AtomicU64::new(1);
pub(crate) fn next_version() -> u64 {
    VERSION.fetch_add(1, Ordering::Relaxed)
}

pub(crate) struct UserBubble {
    /// `Message from [mark] Chat` over the bubble, for a message another
    /// chat sent through Zeron's `send_message`.
    pub sender: Option<PText>,
    pub text: PText,
    pub images: Vec<String>,
    /// Non-image attachments (desktop-sent ZIPs, docs): icon asset + name.
    pub files: Vec<(String, PText)>,
    pub pending: bool,
    /// Stop cancelled this send before it ran.
    pub not_sent: bool,
    pub expanded: bool,
    pub more: PText,
    /// "Not sent: …" under a cancelled bubble.
    pub not_sent_caption: Option<PText>,
    /// Plain prompt Send again submits. Empty when the row was sent.
    pub resend: String,
}

pub(crate) struct Chip {
    pub icon: &'static str,
    pub color: ColorRole,
    pub text: PText,
}

/// An error, as a card: a red wash with lighter red text, and, when signing
/// in fixes it (signed out, a usage limit), a button that starts that.
pub(crate) struct Notice {
    pub text: PText,
    pub action: Option<(&'static str, &'static str)>,
}

/// A decision the chat's coordinator put to the user (`ask_human`), as a
/// card: the question, then a button per option and "Other…" while the
/// Agent's host says it is open. Closed, the options are plain lines and a
/// last line says how it ended.
pub(crate) struct Ask {
    pub question: PText,
    pub options: Vec<(String, PText)>,
    pub state: PromptCard,
    pub footer: Option<PText>,
}

/// An option button's action: `payload` is the prompt's id, a newline, and
/// the answer.
pub const ANSWER_ACTION: &str = "agent-answer";
/// "Other…": the app asks for typed text. `payload` is the prompt's id.
pub const ANSWER_OTHER_ACTION: &str = "agent-answer-other";

// Cores are built once and shared behind Arc; boxing variants only adds a hop.
#[allow(clippy::large_enum_variant)]
pub(crate) enum Content {
    Block(PBlock),
    User(UserBubble),
    Tools(ToolGroup),
    Chip(Chip),
    Notice(Notice),
    Ask(Ask),
    /// One muted line on the agent's side: `Message to [mark] Chat` for a
    /// message this chat's agent sent. Faded while sending.
    Caption { text: PText, pending: bool },
    Image { reference: String },
    Working { since_ms: Option<i64>, streaming: bool },
    /// An agent visual: its height comes from its worker.
    Visual(Arc<crate::visual::VisualSlot>),
}

/// A width-independent row: identity, top gap class and prepared content.
pub(crate) struct RowCore {
    pub key: u64,
    pub version: u64,
    pub kind: RowKind,
    pub entry_id: Arc<str>,
    pub content: Content,
    pub copy_text: String,
}

/// A row in transcript order: shared core + its context-dependent top gap.
#[derive(Clone)]
pub(crate) struct Placed {
    pub core: Arc<RowCore>,
    pub gap: Gap,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Gap {
    First,
    Turn,
    Reply,
    Block,
    Heading,
}

pub(crate) mod geom {
    pub const MARGIN_X: f32 = 18.0;
    /// The message column's width cap on wide screens (iPad, landscape).
    pub const READING_WIDTH: f32 = 768.0;
    pub const GAP_FIRST: f32 = 14.0;
    pub const GAP_TURN: f32 = 30.0;
    pub const GAP_REPLY: f32 = 18.0;
    pub const GAP_BLOCK: f32 = 12.0;
    pub const GAP_HEADING: f32 = 22.0;
    pub const BUBBLE_PAD_X: f32 = 15.0;
    pub const BUBBLE_PAD_Y: f32 = 10.0;
    pub const BUBBLE_RADIUS: f32 = 20.0;
    /// Width of a trailing overflow fade.
    pub const FADE: f32 = 28.0;
    pub const BUBBLE_FOLD_LINES: usize = 8;
    pub const BUBBLE_FOLD_SHOW: usize = 6;
    pub const THUMB: f32 = 76.0;
    pub const FILE_PILL: f32 = 32.0;
    /// Between a caption over a user bubble (an agent sender) and the bubble.
    pub const CAPTION_GAP: f32 = 6.0;
    pub const CHIP_LINE: f32 = 32.0;
    /// Error cards: inner padding, and their action button.
    pub const NOTICE_PAD: f32 = 12.0;
    pub const NOTICE_BUTTON: f32 = 32.0;
    pub const NOTICE_BUTTON_W: f32 = 80.0;
    /// Ask cards: an option button's height, and the space between rows.
    pub const ASK_BUTTON: f32 = 40.0;
    pub const ASK_GAP: f32 = 8.0;
    pub const IMAGE: f32 = 260.0;
    pub const WORKING: f32 = 36.0;
    pub const VISUAL_LOADING: f32 = 18.0;
}

impl Gap {
    pub fn px(self, px: Px) -> f32 {
        use geom::*;
        px.v(match self {
            Gap::First => GAP_FIRST,
            Gap::Turn => GAP_TURN,
            Gap::Reply => GAP_REPLY,
            Gap::Block => GAP_BLOCK,
            Gap::Heading => GAP_HEADING,
        })
    }
}

struct PartState {
    parser: IncrementalParser,
    /// Last source fed to the parser (ptr-cheap equality short-circuit).
    source_len: usize,
    source_hash: u64,
    streaming: bool,
    blocks: Vec<(Arc<TopBlock>, Option<Arc<RowCore>>, Vec<PrRef>)>,
}

struct EntryState {
    entry: Arc<SessionMessageEntry>,
    sig: u64,
    rows: Vec<Placed>,
}

/// How many entries back from the transcript's end `Full` density looks for
/// its latest non-subagent tool group (matches desktop `Density.REACH = 24`).
const DENSITY_REACH: usize = 24;

/// Builds rows incrementally across snapshots.
#[derive(Default)]
pub(crate) struct RowBuilder {
    parts: HashMap<String, PartState>,
    /// Reasoning parts' parse + prepared detail, keyed `{entry}#{part}`.
    pub(crate) thoughts: HashMap<String, ThoughtState>,
    entries: HashMap<String, EntryState>,
    pending: HashMap<String, (String, Arc<RowCore>)>,
    working: Option<Arc<RowCore>>,
    /// How much of a turn's thinking and tool calls to show.
    pub density: TranscriptDensity,
    pub expanded: HashSet<u64>,
    pub collapsed: HashSet<u64>,
    /// Per-tool inline detail overrides (row detail key → open).
    pub detail_open: HashMap<u64, bool>,
    /// Visual rows' links to their workers, by visual id (kept across
    /// rebuilds: the worker holds the same slot).
    pub visual_slots: HashMap<String, Arc<crate::visual::VisualSlot>>,
    /// The inbox of the Agent this chat coordinates, as its host last sent
    /// it (`None` until then): what says whether an ask card is open.
    pub prompts: Option<Arc<Vec<InboxItem>>>,
}

/// Whether a user entry produces no visible rows (e.g. a subagent wake notice).
fn is_hidden_entry(entry: &SessionMessageEntry) -> bool {
    if entry.role != MessageRole::User {
        return false;
    }
    let text: String = entry
        .parts
        .iter()
        .filter_map(|p| match p {
            MessagePart::Text { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n");
    zeron_proto::delegation::wake_notice(&text).is_some()
}

pub(crate) fn quick_hash(s: &str) -> u64 {
    // Change detector for a part's text: the whole text, so a same-length
    // rewrite is caught too. Only parts of messages that changed get here,
    // and re-parsing them is already linear in their length.
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    s.hash(&mut h);
    h.finish()
}

impl RowBuilder {
    /// Rows for `input`, reusing every row whose source is unchanged.
    pub fn build(&mut self, ctx: &mut Ctx, input: &TranscriptInput) -> Vec<Placed> {
        let featured_group = self.featured_group(input);
        let mut out: Vec<Placed> = Vec::with_capacity(self.entries.len() * 2 + 4);
        let mut live_entries: HashSet<&str> = HashSet::with_capacity(input.entries.len());
        let mut live_parts: HashSet<String> = HashSet::new();
        let mut prev_role: Option<MessageRole> = None;
        for entry in &input.entries {
            live_entries.insert(entry.id.as_str());
            let first = out.is_empty();
            let featured = featured_group
                .filter(|(id, _)| *id == entry.id.as_str())
                .map(|(_, gix)| gix);
            let sig = self.entry_sig(entry, first, prev_role, featured, input.workspace.as_deref());
            let reuse = self
                .entries
                .get(&entry.id)
                .filter(|s| Arc::ptr_eq(&s.entry, entry) && s.sig == sig)
                .map(|s| s.rows.clone());
            let rows = match reuse {
                Some(rows) => {
                    for part in &entry.parts {
                        if matches!(part, MessagePart::Text { .. } | MessagePart::Reasoning { .. }) {
                            live_parts.insert(format!("{}#{}", entry.id, part.id()));
                        }
                    }
                    rows
                }
                None => {
                    let rows = self.entry_rows(ctx, entry, first, prev_role, featured, input.workspace.as_deref(), &mut live_parts);
                    self.entries.insert(
                        entry.id.clone(),
                        EntryState {
                            entry: entry.clone(),
                            sig,
                            rows: rows.clone(),
                        },
                    );
                    rows
                }
            };
            if !rows.is_empty() {
                prev_role = Some(entry.role);
            }
            out.extend(rows);
        }
        self.entries.retain(|id, _| live_entries.contains(id.as_str()));
        self.parts.retain(|id, _| live_parts.contains(id));
        self.thoughts.retain(|id, _| live_parts.contains(id));

        // Optimistic sends not yet echoed by the host.
        let mut live_pending = HashSet::new();
        for p in &input.pending {
            if live_entries.contains(p.id.as_str()) {
                continue;
            }
            live_pending.insert(p.id.clone());
            let gap = if out.is_empty() { Gap::First } else { Gap::Turn };
            let cached = self
                .pending
                .get(&p.id)
                .filter(|(text, _)| *text == p.text)
                .map(|(_, row)| row.clone());
            let core = cached.unwrap_or_else(|| {
                let row = Arc::new(self.user_row(ctx, &p.id, &p.text, true, false, None));
                self.pending.insert(p.id.clone(), (p.text.clone(), row.clone()));
                row
            });
            out.push(Placed { core, gap });
        }
        self.pending.retain(|id, _| live_pending.contains(id));

        if input.working {
            let stale = self
                .working
                .as_ref()
                .is_none_or(|w| !matches!(&w.content, Content::Working { since_ms, streaming } if *since_ms == input.working_since_ms && *streaming == input.streaming));
            if stale {
                self.working = Some(Arc::new(RowCore {
                    key: row_key("#working"),
                    version: next_version(),
                    kind: RowKind::Working,
                    entry_id: Arc::from(""),
                    content: Content::Working {
                        since_ms: input.working_since_ms,
                        streaming: input.streaming,
                    },
                    copy_text: String::new(),
                }));
            }
            let core = self.working.clone().expect("set above");
            out.push(Placed { core, gap: Gap::Reply });
        }
        out
    }

    /// Drop cached rows owning `key` so the next build re-prepares them
    /// (disclosure toggles). Only that entry pays.
    pub fn invalidate(&mut self, key: u64) {
        self.entries.retain(|_, s| !s.rows.iter().any(|p| p.core.key == key));
        self.pending.retain(|_, (_, row)| row.key != key);
    }

    /// Drop only the markdown blocks that reference `pr`, so resolving one
    /// pull-request mark never rebuilds unrelated rows or bumps their versions.
    pub fn invalidate_pr(&mut self, pr: &PrRef) -> bool {
        let mut invalidated_entries: HashSet<String> = HashSet::new();
        for (pkey, state) in &mut self.parts {
            let mut touched = false;
            for (_, core, prs) in &mut state.blocks {
                if prs.contains(pr) {
                    *core = None;
                    touched = true;
                }
            }
            if touched {
                state.source_len = usize::MAX;
                if let Some(entry_id) = pkey.split('#').next() {
                    invalidated_entries.insert(entry_id.to_owned());
                }
            }
        }
        if invalidated_entries.is_empty() {
            return false;
        }
        self.entries.retain(|id, _| !invalidated_entries.contains(id));
        true
    }

    /// The single non-subagent tool group singled out by the current density:
    /// - `Full`: the latest non-subagent tool group within the last `DENSITY_REACH` entries (stays open).
    /// - `InProgress`: the trailing non-subagent tool group at the very end of the transcript (peeks 1 row when closed).
    /// - `Summary` / `Expanded`: none.
    fn featured_group<'a>(&self, input: &'a TranscriptInput) -> Option<(&'a str, usize)> {
        match self.density {
            TranscriptDensity::Full => input
                .entries
                .iter()
                .rev()
                .take(DENSITY_REACH)
                .find_map(|entry| {
                    if entry.role != MessageRole::Assistant {
                        return None;
                    }
                    let (gix, _) = self.last_ordinary_group(entry)?;
                    Some((entry.id.as_str(), gix))
                }),
            TranscriptDensity::InProgress => {
                let has_live_pending = input
                    .pending
                    .iter()
                    .any(|p| !input.entries.iter().any(|e| e.id == p.id));
                if has_live_pending {
                    return None;
                }
                input
                    .entries
                    .iter()
                    .rev()
                    .find(|entry| !is_hidden_entry(entry))
                    .and_then(|entry| {
                        if entry.role != MessageRole::Assistant {
                            return None;
                        }
                        let (gix, trailing) = self.last_ordinary_group(entry)?;
                        trailing.then_some((entry.id.as_str(), gix))
                    })
            }
            TranscriptDensity::Summary | TranscriptDensity::Expanded => None,
        }
    }

    /// Whether `part` is ordinary work (ordinary tool call or non-empty
    /// reasoning — excluding ask cards, outgoing messages, delegating,
    /// started chats, subagent spawn cards, visuals, images, etc.).
    fn is_ordinary_work(&self, part: &MessagePart) -> bool {
        match part {
            MessagePart::Tool { call, output, .. } => {
                !call.is_subagent_spawn()
                    && zeron_proto::agent_messages::outgoing_messages(call).is_none()
                    && zeron_proto::delegation::delegating(call).is_none()
                    && zeron_proto::agent_messages::started_chats(call, output.as_deref()).is_none()
                    && self.ask_card(part).is_none()
            }
            MessagePart::Reasoning { text, .. } => !text.trim().is_empty(),
            _ => false,
        }
    }

    /// The last non-subagent tool group index in `entry` and whether nothing
    /// visible follows it in `entry.parts`. Mirrors `entry_rows` grouping.
    fn last_ordinary_group(&self, entry: &SessionMessageEntry) -> Option<(usize, bool)> {
        if entry.role == MessageRole::User {
            return None;
        }
        let mut group_ix = 0usize;
        let mut pending_agents: Option<bool> = None;
        let mut last_ordinary: Option<usize> = None;
        let mut last_was_ordinary = false;
        let flush = |group_ix: &mut usize,
                     pending_agents: &mut Option<bool>,
                     last_ordinary: &mut Option<usize>,
                     last_was_ordinary: &mut bool| {
            let Some(is_agents) = pending_agents.take() else {
                return;
            };
            let ix = *group_ix;
            *group_ix += 1;
            if is_agents {
                *last_was_ordinary = false;
            } else {
                *last_ordinary = Some(ix);
                *last_was_ordinary = true;
            }
        };
        for part in &entry.parts {
            match part {
                MessagePart::Tool { call, .. }
                    if let Some(sent) = zeron_proto::agent_messages::outgoing_messages(call) =>
                {
                    flush(&mut group_ix, &mut pending_agents, &mut last_ordinary, &mut last_was_ordinary);
                    if !sent.is_empty() {
                        last_was_ordinary = false;
                    }
                }
                MessagePart::Tool { call, .. }
                    if let Some((_, started)) = zeron_proto::delegation::delegating(call) =>
                {
                    flush(&mut group_ix, &mut pending_agents, &mut last_ordinary, &mut last_was_ordinary);
                    if !started.is_empty() {
                        last_was_ordinary = false;
                    }
                }
                MessagePart::Tool { call, output, .. }
                    if let Some(started) = zeron_proto::agent_messages::started_chats(call, output.as_deref()) =>
                {
                    flush(&mut group_ix, &mut pending_agents, &mut last_ordinary, &mut last_was_ordinary);
                    if !started.is_empty() {
                        last_was_ordinary = false;
                    }
                }
                MessagePart::Tool { .. } if self.ask_card(part).is_some() => {
                    flush(&mut group_ix, &mut pending_agents, &mut last_ordinary, &mut last_was_ordinary);
                    last_was_ordinary = false;
                }
                MessagePart::Tool { call, .. } => {
                    let spawn = call.is_subagent_spawn();
                    if pending_agents.is_some_and(|a| a != spawn) {
                        flush(&mut group_ix, &mut pending_agents, &mut last_ordinary, &mut last_was_ordinary);
                    }
                    pending_agents = Some(spawn);
                }
                MessagePart::Reasoning { text, .. } if !text.trim().is_empty() => {
                    if pending_agents == Some(true) {
                        flush(&mut group_ix, &mut pending_agents, &mut last_ordinary, &mut last_was_ordinary);
                    }
                    pending_agents = Some(false);
                }
                MessagePart::Reasoning { .. } => {}
                MessagePart::Text { text, .. } => {
                    flush(&mut group_ix, &mut pending_agents, &mut last_ordinary, &mut last_was_ordinary);
                    if !text.trim().is_empty() {
                        last_was_ordinary = false;
                    }
                }
                MessagePart::Image { .. }
                | MessagePart::Visual { .. }
                | MessagePart::Input { .. }
                | MessagePart::Error { .. }
                | MessagePart::Fork { .. }
                | MessagePart::Switch { .. } => {
                    flush(&mut group_ix, &mut pending_agents, &mut last_ordinary, &mut last_was_ordinary);
                    last_was_ordinary = false;
                }
            }
        }
        flush(&mut group_ix, &mut pending_agents, &mut last_ordinary, &mut last_was_ordinary);
        last_ordinary.map(|ix| (ix, last_was_ordinary))
    }

    /// Context outside the entry that changes its rows: gaps, density, featured
    /// group, and an agent message's sender as the workspace lists it (a rename,
    /// a provider).
    fn entry_sig(
        &self,
        entry: &SessionMessageEntry,
        first: bool,
        prev: Option<MessageRole>,
        featured: Option<usize>,
        workspace: Option<&WorkspaceSnapshot>,
    ) -> u64 {
        let gaps = (first as u64)
            | ((prev.map_or(0, |r| r as u64 + 1)) << 1)
            | ((self.density as u64) << 4)
            | ((featured.map_or(0, |ix| ix as u64 + 1)) << 8);
        use std::hash::{Hash, Hasher};
        if entry.role != MessageRole::User {
            // Messages this agent sent: each recipient as the workspace lists it.
            let mut h = None::<std::collections::hash_map::DefaultHasher>;
            for part in &entry.parts {
                let MessagePart::Tool { call, chats, .. } = part else { continue };
                // And the chats it handed work to.
                if zeron_proto::delegation::delegating(call).is_some() {
                    let h = h.get_or_insert_with(|| {
                        let mut h = std::collections::hash_map::DefaultHasher::new();
                        gaps.hash(&mut h);
                        h
                    });
                    for chat in chats {
                        recipient_chat(chat, workspace).hash(h);
                        delegated_state(chat, workspace).hash(h);
                    }
                }
                for message in zeron_proto::agent_messages::outgoing_messages(call).into_iter().flatten() {
                    let h = h.get_or_insert_with(|| {
                        let mut h = std::collections::hash_map::DefaultHasher::new();
                        gaps.hash(&mut h);
                        h
                    });
                    recipient_chat(&message.chat, workspace).hash(h);
                }
                if let Some(card) = self.ask_card(part) {
                    let h = h.get_or_insert_with(|| {
                        let mut h = std::collections::hash_map::DefaultHasher::new();
                        gaps.hash(&mut h);
                        h
                    });
                    card.hash(h);
                }
                if let MessagePart::Tool { output, .. } = part
                    && let Some(started) = zeron_proto::agent_messages::started_chats(call, output.as_deref())
                {
                    for chat in started {
                        let h = h.get_or_insert_with(|| {
                            let mut h = std::collections::hash_map::DefaultHasher::new();
                            gaps.hash(&mut h);
                            h
                        });
                        started_caption(&chat, workspace).hash(h);
                    }
                }
            }
            return h.map_or(gaps, |h| h.finish());
        }
        let Some(MessagePart::Text { text, .. }) = entry.parts.iter().find(|p| matches!(p, MessagePart::Text { .. })) else {
            return gaps;
        };
        let Some((sender, _)) = zeron_proto::agent_messages::agent_message_sender(text) else {
            return gaps;
        };
        let mut h = std::collections::hash_map::DefaultHasher::new();
        gaps.hash(&mut h);
        sender_chat(&sender, workspace).hash(&mut h);
        agent_line::sig(&sender, workspace, &mut h);
        h.finish()
    }

    /// What the ask card for `part` shows, when `part` is an `ask_human`
    /// call that went through (a refused one stays an ordinary failed tool).
    fn ask_card(&self, part: &MessagePart) -> Option<PromptCard> {
        let MessagePart::Tool { call, is_error: false, resolved, output, .. } = part else {
            return None;
        };
        let asked = zeron_proto::agent_messages::asked_human(call, output.as_deref())?;
        Some(prompt_card(self.prompts.as_ref().map(|inbox| inbox.as_slice()), asked.item_id.as_deref(), &asked.question, !*resolved))
    }

    #[allow(clippy::too_many_arguments)]
    fn entry_rows(
        &mut self,
        ctx: &mut Ctx,
        entry: &SessionMessageEntry,
        first: bool,
        prev: Option<MessageRole>,
        featured: Option<usize>,
        workspace: Option<&WorkspaceSnapshot>,
        live_parts: &mut HashSet<String>,
    ) -> Vec<Placed> {
        let mut rows: Vec<Placed> = Vec::new();
        let gap_for = |rows: &Vec<Placed>, heading: bool| {
            if rows.is_empty() {
                if first {
                    Gap::First
                } else if prev == Some(MessageRole::User) || prev.is_none() {
                    Gap::Reply
                } else {
                    Gap::Block
                }
            } else if heading {
                Gap::Heading
            } else {
                Gap::Block
            }
        };
        if entry.role == MessageRole::User {
            let text: String = entry
                .parts
                .iter()
                .filter_map(|p| match p {
                    MessagePart::Text { text, .. } => Some(text.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("\n");
            let gap = if first { Gap::First } else { Gap::Turn };
            // Zeron waking it with what its subagents came to: nobody's words,
            // and nothing to show (the agent goes on, as after a native
            // subagent's return).
            if zeron_proto::delegation::wake_notice(&text).is_some() {
                return rows;
            }
            if let Some(label) = zeron_client::sleep::wake_badge_label(&text) {
                rows.push(Placed { core: Arc::new(chip_row(ctx, &entry.id, "wake", "moon", ColorRole::TextTertiary, &label, WhiteSpace::Normal)), gap });
                return rows;
            }
            let not_sent = entry.status == Some(MessageStatus::Aborted);
            rows.push(Placed { core: Arc::new(self.user_row(ctx, &entry.id, &text, false, not_sent, workspace)), gap });
            return rows;
        }
        let streaming = entry.status == Some(MessageStatus::Streaming);
        if self.density == TranscriptDensity::Summary {
            let work_tools: Vec<&MessagePart> = entry
                .parts
                .iter()
                .filter(|p| self.is_ordinary_work(p))
                .collect();
            if !work_tools.is_empty() {
                self.entry_rows_summary(ctx, entry, streaming, &work_tools, &gap_for, workspace, live_parts, &mut rows);
                return rows;
            }
        }
        let mut tools: Vec<&MessagePart> = Vec::new();
        let mut group_ix = 0usize;
        let flush_tools = |this: &mut Self, ctx: &mut Ctx, rows: &mut Vec<Placed>, tools: &mut Vec<&MessagePart>, group_ix: &mut usize, tail: bool| {
            if tools.is_empty() {
                return;
            }
            let ix = *group_ix;
            let id = format!("{}#g{}", entry.id, ix);
            *group_ix += 1;
            let gap = gap_for(rows, false);
            let agents = tools.iter().any(|p| matches!(p, MessagePart::Tool { call, .. } if call.is_subagent_spawn()));
            let is_featured = !agents && featured == Some(ix);
            let row = this.tool_row(ctx, &entry.id, &id, tools, streaming && tail, agents, is_featured, None);
            rows.push(Placed { core: Arc::new(row), gap });
            tools.clear();
        };
        let nparts = entry.parts.len();
        for (pi, part) in entry.parts.iter().enumerate() {
            match part {
                // Consecutive tools and thoughts share a group; subagent
                // spawns never share one with ordinary tools (desktop genus).
                MessagePart::Tool { call, .. }
                    if zeron_proto::agent_messages::outgoing_messages(call).is_some()
                        || zeron_proto::delegation::delegating(call).is_some()
                        || self.ask_card(part).is_some() =>
                {
                    flush_tools(self, ctx, &mut rows, &mut tools, &mut group_ix, false);
                    self.emit_non_work_part(ctx, entry, part, pi, nparts, streaming, &gap_for, workspace, live_parts, &mut rows);
                }
                MessagePart::Tool { call, output, .. }
                    if zeron_proto::agent_messages::started_chats(call, output.as_deref()).is_some() =>
                {
                    flush_tools(self, ctx, &mut rows, &mut tools, &mut group_ix, false);
                    self.emit_non_work_part(ctx, entry, part, pi, nparts, streaming, &gap_for, workspace, live_parts, &mut rows);
                }
                MessagePart::Tool { call, .. } => {
                    let spawn = call.is_subagent_spawn();
                    let genus_flip = tools.iter().any(|p| match p {
                        MessagePart::Tool { call, .. } => call.is_subagent_spawn() != spawn,
                        _ => spawn,
                    });
                    if genus_flip {
                        flush_tools(self, ctx, &mut rows, &mut tools, &mut group_ix, false);
                    }
                    tools.push(part);
                }
                MessagePart::Reasoning { text, .. } if !text.trim().is_empty() => {
                    if tools.iter().any(|p| matches!(p, MessagePart::Tool { call, .. } if call.is_subagent_spawn())) {
                        flush_tools(self, ctx, &mut rows, &mut tools, &mut group_ix, false);
                    }
                    live_parts.insert(format!("{}#{}", entry.id, part.id()));
                    tools.push(part);
                }
                MessagePart::Reasoning { .. } => {}
                _ => {
                    flush_tools(self, ctx, &mut rows, &mut tools, &mut group_ix, false);
                    self.emit_non_work_part(ctx, entry, part, pi, nparts, streaming, &gap_for, workspace, live_parts, &mut rows);
                }
            }
        }
        flush_tools(self, ctx, &mut rows, &mut tools, &mut group_ix, true);
        rows
    }

    /// Summary (`compact`) layout for an assistant entry that has ordinary work:
    /// fold all ordinary tools/thoughts (and intermediate text before the final
    /// trailing text run when settled) into `{entry.id}#work` where the first
    /// work item sits. Special tools, subagent spawn cards, visuals/images and
    /// trailing settled text render outside the fold.
    #[allow(clippy::too_many_arguments)]
    fn entry_rows_summary<F>(
        &mut self,
        ctx: &mut Ctx,
        entry: &SessionMessageEntry,
        streaming: bool,
        work_tools: &[&MessagePart],
        gap_for: &F,
        workspace: Option<&WorkspaceSnapshot>,
        live_parts: &mut HashSet<String>,
        rows: &mut Vec<Placed>,
    ) where
        F: Fn(&Vec<Placed>, bool) -> Gap,
    {
        let said = |p: &MessagePart| matches!(p, MessagePart::Text { text, .. } if !text.trim().is_empty());
        let reply_start = if streaming {
            None
        } else {
            entry.parts.iter().rposition(said).map(|mut start| {
                while start > 0 && said(&entry.parts[start - 1]) {
                    start -= 1;
                }
                start
            })
        };
        for part in work_tools {
            if matches!(part, MessagePart::Reasoning { .. }) {
                live_parts.insert(format!("{}#{}", entry.id, part.id()));
            }
        }
        let summary_override = (!streaming)
            .then_some(entry.duration_ms)
            .flatten()
            .filter(|&ms| ms > 0)
            .map(|ms| format!("Worked for {}", super::tools::format_elapsed((ms / 1000).max(1))));

        let mut placed_work = false;
        let mut agents_group: Vec<&MessagePart> = Vec::new();
        let mut group_ix = 0usize;
        let flush_agents = |this: &mut Self,
                            ctx: &mut Ctx,
                            rows: &mut Vec<Placed>,
                            agents_group: &mut Vec<&MessagePart>,
                            group_ix: &mut usize,
                            tail: bool| {
            if agents_group.is_empty() {
                return;
            }
            let id = format!("{}#g{}", entry.id, *group_ix);
            *group_ix += 1;
            let gap = gap_for(rows, false);
            let row = this.tool_row(ctx, &entry.id, &id, agents_group, streaming && tail, true, false, None);
            rows.push(Placed { core: Arc::new(row), gap });
            agents_group.clear();
        };
        let nparts = entry.parts.len();
        for (pi, part) in entry.parts.iter().enumerate() {
            let part_is_work = self.is_ordinary_work(part) || (said(part) && reply_start.is_none_or(|start| pi < start));
            if part_is_work {
                if !placed_work {
                    flush_agents(self, ctx, rows, &mut agents_group, &mut group_ix, false);
                    let id = format!("{}#work", entry.id);
                    let gap = gap_for(rows, false);
                    let row = self.tool_row(
                        ctx,
                        &entry.id,
                        &id,
                        work_tools,
                        streaming,
                        false,
                        false,
                        summary_override.as_deref(),
                    );
                    rows.push(Placed { core: Arc::new(row), gap });
                    placed_work = true;
                }
                continue;
            }
            match part {
                MessagePart::Tool { call, .. } if call.is_subagent_spawn() => {
                    agents_group.push(part);
                }
                MessagePart::Reasoning { .. } => {}
                _ => {
                    flush_agents(self, ctx, rows, &mut agents_group, &mut group_ix, false);
                    self.emit_non_work_part(ctx, entry, part, pi, nparts, streaming, gap_for, workspace, live_parts, rows);
                }
            }
        }
        flush_agents(self, ctx, rows, &mut agents_group, &mut group_ix, true);
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_non_work_part<F>(
        &mut self,
        ctx: &mut Ctx,
        entry: &SessionMessageEntry,
        part: &MessagePart,
        pi: usize,
        nparts: usize,
        streaming: bool,
        gap_for: &F,
        workspace: Option<&WorkspaceSnapshot>,
        live_parts: &mut HashSet<String>,
        rows: &mut Vec<Placed>,
    ) where
        F: Fn(&Vec<Placed>, bool) -> Gap,
    {
        match part {
            MessagePart::Tool { id, call, is_error, resolved, .. }
                if let Some(sent) = zeron_proto::agent_messages::outgoing_messages(call) =>
            {
                for (mi, message) in sent.iter().enumerate() {
                    let gap = gap_for(rows, false);
                    let row = self.outgoing_row(ctx, &entry.id, &format!("{id}.m{mi}"), message, !*resolved, *is_error, workspace);
                    rows.push(Placed { core: Arc::new(row), gap });
                }
            }
            MessagePart::Tool { id, call, is_error, resolved, chats, .. }
                if let Some((kind, started)) = zeron_proto::delegation::delegating(call) =>
            {
                for (mi, one) in started.iter().enumerate() {
                    let gap = gap_for(rows, false);
                    let chat = chats.get(mi).filter(|chat| !chat.is_empty());
                    let failed = *is_error || (!chats.is_empty() && chat.is_none());
                    let lead = delegated_lead(kind, failed);
                    let core = delegated_row_core(
                        ctx,
                        &entry.id,
                        &format!("{id}.d{mi}"),
                        lead,
                        chat.or(one.chat.as_ref()),
                        one,
                        !*resolved,
                        workspace,
                    );
                    rows.push(Placed { core: Arc::new(core), gap });
                }
            }
            MessagePart::Tool { id, call, is_error, resolved, output, .. }
                if let Some(started) = zeron_proto::agent_messages::started_chats(call, output.as_deref()) =>
            {
                for (ci, chat) in started.iter().enumerate() {
                    let gap = gap_for(rows, false);
                    let row = self.started_row(ctx, &entry.id, &format!("{id}.c{ci}"), chat, !*resolved, *is_error, workspace);
                    rows.push(Placed { core: Arc::new(row), gap });
                }
            }
            MessagePart::Tool { id, call, output, .. } if self.ask_card(part).is_some() => {
                if let (Some(asked), Some(state)) = (zeron_proto::agent_messages::asked_human(call, output.as_deref()), self.ask_card(part)) {
                    let gap = gap_for(rows, false);
                    rows.push(Placed { core: Arc::new(ask_row(ctx, &entry.id, &format!("{id}.ask"), &asked, state)), gap });
                }
            }
            MessagePart::Text { id, text } => {
                let pkey = format!("{}#{}", entry.id, id);
                live_parts.insert(pkey.clone());
                let part_streaming = streaming && pi + 1 == nparts;
                let blocks = self.text_blocks(ctx, &pkey, text, part_streaming);
                for (bi, (_, core)) in blocks.iter().enumerate() {
                    let heading = matches!(core.content, Content::Block(PBlock::Heading(_)));
                    let gap = gap_for(rows, heading && bi > 0);
                    rows.push(Placed { core: core.clone(), gap });
                }
            }
            MessagePart::Image { id, path, .. } => {
                let gap = gap_for(rows, false);
                let core = Arc::new(RowCore {
                    key: row_key(&format!("{}#{}", entry.id, id)),
                    version: next_version(),
                    kind: RowKind::Image,
                    entry_id: Arc::from(entry.id.as_str()),
                    content: Content::Image { reference: path.clone() },
                    copy_text: String::new(),
                });
                rows.push(Placed { core, gap });
            }
            MessagePart::Visual { id, path, title } => {
                let gap = gap_for(rows, false);
                let slot = self
                    .visual_slots
                    .entry(id.clone())
                    .or_insert_with(|| crate::visual::VisualSlot::new(id, path, title))
                    .clone();
                let core = Arc::new(RowCore {
                    key: row_key(&format!("{}#{}", entry.id, id)),
                    version: next_version(),
                    kind: RowKind::Visual,
                    entry_id: Arc::from(entry.id.as_str()),
                    content: Content::Visual(slot),
                    copy_text: title.clone(),
                });
                rows.push(Placed { core, gap });
            }
            MessagePart::Input { id, questions, resolved, answers, .. } => {
                use zeron_proto::view::InputOutcome;
                let (text, white_space) = match zeron_proto::view::input_outcome(questions, *resolved, answers.as_deref()) {
                    InputOutcome::Pending => (questions.first().map_or("Awaiting your answer…".to_owned(), |q| q.question.clone()), WhiteSpace::Normal),
                    // Resolved before answers were recorded.
                    InputOutcome::Unrecorded => ("Answered a question".to_owned(), WhiteSpace::Normal),
                    InputOutcome::Closed(line) => (line.to_string(), WhiteSpace::Normal),
                    // `Recherche → Deep dive`, one line per question: each
                    // line is already single-line, so the breaks are the joins.
                    InputOutcome::Answered(lines) => (lines.iter().map(ToString::to_string).collect::<Vec<_>>().join("\n"), WhiteSpace::PreLine),
                };
                let gap = gap_for(rows, false);
                rows.push(Placed { core: Arc::new(chip_row(ctx, &entry.id, id, "questionmark.bubble", ColorRole::Accent, &text, white_space)), gap });
            }
            MessagePart::Error { id, message } => {
                let gap = gap_for(rows, false);
                rows.push(Placed { core: Arc::new(notice_row(ctx, &entry.id, id, message)), gap });
            }
            MessagePart::Fork { id, source_title, .. } => {
                let gap = gap_for(rows, false);
                let text = format!("Forked from {source_title}");
                rows.push(Placed { core: Arc::new(chip_row(ctx, &entry.id, id, "arrow.triangle.branch", ColorRole::TextTertiary, &text, WhiteSpace::Normal)), gap });
            }
            MessagePart::Switch { id, from, to, from_harness, to_harness } => {
                let gap = gap_for(rows, false);
                rows.push(Placed {
                    core: Arc::new(switch_row(ctx, &entry.id, id, (from, from_harness.as_deref()), (to, to_harness.as_deref()))),
                    gap,
                });
            }
            _ => {}
        }
    }

    fn text_blocks(&mut self, ctx: &mut Ctx, pkey: &str, text: &str, streaming: bool) -> Vec<(Arc<TopBlock>, Arc<RowCore>)> {
        let hash = quick_hash(text);
        let state = self.parts.entry(pkey.to_owned()).or_insert_with(|| PartState {
            parser: IncrementalParser::new(),
            source_len: usize::MAX,
            source_hash: 0,
            streaming,
            blocks: Vec::new(),
        });
        if state.source_len == text.len() && state.source_hash == hash && state.streaming == streaming {
            return state
                .blocks
                .iter()
                .filter_map(|(b, core, _)| core.as_ref().map(|c| (b.clone(), c.clone())))
                .collect();
        }
        state.parser.set_text(text);
        state.source_len = text.len();
        state.source_hash = hash;
        state.streaming = streaming;
        let tree = if streaming { state.parser.display_tree() } else { state.parser.tree().clone() };
        let mut next = Vec::with_capacity(tree.blocks.len());
        let mut out = Vec::with_capacity(tree.blocks.len());
        for (bi, block) in tree.blocks.iter().enumerate() {
            let copy = text.get(block.range.clone()).unwrap_or("").trim_end();
            // Same rendering isn't enough: the source can still differ (a
            // closing `**` that renders identically) and Copy reads the source.
            let reuse = state
                .blocks
                .get(bi)
                .and_then(|(b, core, prs)| {
                    let core = core.as_ref()?;
                    ((Arc::ptr_eq(b, block) || b.block == block.block) && core.copy_text == copy)
                        .then(|| (core.clone(), prs.clone()))
                });
            let (core, block_prs) = reuse.unwrap_or_else(|| {
                let id = format!("{pkey}.{bi}");
                // Each block is its own row: its formulas share one budget.
                ctx.math_area = 0.0;
                let mut block_prs = Vec::new();
                let content = {
                    let mut local = Ctx {
                        typo: ctx.typo,
                        cache: ctx.cache,
                        math: ctx.math,
                        math_failures: ctx.math_failures,
                        in_table: ctx.in_table,
                        math_area: 0.0,
                        prs: Some(&mut block_prs),
                    };
                    prepare_block(&mut local, &block.block, 0, false)
                };
                if let Some(all_prs) = ctx.prs.as_deref_mut() {
                    for pr in &block_prs {
                        if !all_prs.contains(pr) {
                            all_prs.push(pr.clone());
                        }
                    }
                }
                let core = Arc::new(RowCore {
                    key: row_key(&id),
                    version: next_version(),
                    kind: RowKind::Markdown,
                    entry_id: Arc::from(pkey.split('#').next().unwrap_or("")),
                    content: Content::Block(content),
                    copy_text: copy.to_owned(),
                });
                (core, block_prs)
            });
            out.push((block.clone(), core.clone()));
            next.push((block.clone(), Some(core), block_prs));
        }
        state.blocks = next;
        out
    }

    /// A message this chat's agent sent another (`send_message`): one line
    /// naming the recipient. Faded while sending; a failed send says so.
    #[allow(clippy::too_many_arguments)]
    fn outgoing_row(
        &mut self,
        ctx: &mut Ctx,
        entry_id: &str,
        part_id: &str,
        message: &zeron_proto::agent_messages::OutgoingMessage,
        pending: bool,
        failed: bool,
        workspace: Option<&WorkspaceSnapshot>,
    ) -> RowCore {
        let (title, harness, id) = recipient_chat(&message.chat, workspace);
        let lead = if failed { "Couldn't message" } else { "Message to" };
        RowCore {
            key: row_key(&format!("{entry_id}#{part_id}")),
            version: next_version(),
            // Agent content, not a prompt: user rows anchor the turn scroll.
            kind: RowKind::Markdown,
            entry_id: Arc::from(entry_id),
            content: Content::Caption { text: chat_caption(ctx, lead, &title, harness.as_deref(), id.as_deref()), pending },
            copy_text: format!("{lead} {title}"),
        }
    }

    /// A chat this agent started: "Started worker" / "Started chat", naming
    /// the new chat. Faded until the call returns; a failure says so.
    /// Wording matches the desktop transcript; live status stays on the board.
    #[allow(clippy::too_many_arguments)]
    fn started_row(
        &mut self,
        ctx: &mut Ctx,
        entry_id: &str,
        part_id: &str,
        chat: &zeron_proto::agent_messages::StartedChat,
        pending: bool,
        failed: bool,
        workspace: Option<&WorkspaceSnapshot>,
    ) -> RowCore {
        let lead = match (failed, chat.worker) {
            (true, true) => "Couldn't start worker",
            (true, false) => "Couldn't start chat",
            (false, true) => "Started worker",
            (false, false) => "Started chat",
        };
        let (title, harness, open) = started_caption(chat, workspace);
        RowCore {
            key: row_key(&format!("{entry_id}#{part_id}")),
            version: next_version(),
            kind: RowKind::Markdown,
            entry_id: Arc::from(entry_id),
            content: Content::Caption { text: chat_caption(ctx, lead, &title, harness.as_deref(), open.as_deref()), pending },
            copy_text: format!("{lead} {title}"),
        }
    }

    fn user_row(&mut self, ctx: &mut Ctx, id: &str, content: &str, pending: bool, not_sent: bool, workspace: Option<&WorkspaceSnapshot>) -> RowCore {
        let key = row_key(&format!("{id}#u"));
        // An agent's message or webhook trigger: its sender rides over the
        // bubble, and only the body under the routing header goes in it.
        let (sender, content) = match zeron_proto::agent_messages::agent_message_sender(content) {
            Some((sender, body)) => (Some(agent_line::caption(ctx, content, &sender, workspace, self.expanded.contains(&key))), body),
            None => match zeron_proto::webhooks::webhook_message_sender(content) {
                Some((sender, body)) => (Some(agent_line::webhook_caption(ctx, &sender)), body),
                None => (None, content),
            },
        };
        // Shared parser: strips the image trailer *and* hidden Appshot context.
        let parsed = zeron_client::attachments::parse_user_message(content);
        let (size, lh) = TYPE.body;
        let style = ctx.typo.style(Family::Sans, Weight::Regular, false, size);
        let lh = ctx.typo.px(lh);
        // Chips stand in for their attachments (as on the desktop): those
        // leave the strip, and an image chip opens its upload on tap.
        let mentions = zeron_proto::attachment_mentions::attachment_mentions(&parsed.text);
        let chipped = |path: &str| mentions.iter().any(|mention| mention.names_attachment(path));
        let previews: Vec<(u32, String)> = mentions
            .iter()
            .filter(|mention| {
                mention.is_image
                    || zeron_proto::attachment_mentions::is_image_path(&mention.label)
            })
            .filter_map(|mention| {
                let image = parsed.images.iter().find(|image| mention.names_attachment(&image.path))?;
                Some((mention.index, image.path.clone()))
            })
            .collect();
        let link_style = ctx.typo.style(Family::Sans, Weight::Medium, false, size);
        let text = prepare_user_text(
            ctx,
            parsed.text.trim(),
            style,
            link_style,
            lh,
            &previews,
        );
        // Copied text reads attachment chips as their plain label.
        let body = zeron_proto::attachment_mentions::attachment_mention_prompt(&parsed.text);
        let (msize, mlh) = TYPE.small;
        let mstyle = ctx.typo.style(Family::Sans, Weight::Medium, false, msize);
        // Only images go to image widgets; other files (desktop-sent ZIPs)
        // get a name pill, never an image load.
        let (images, others): (Vec<_>, Vec<_>) = parsed
            .images
            .into_iter()
            .filter(|i| !chipped(&i.path))
            .partition(|i| zeron_proto::attachment_mentions::is_image_path(&i.path));
        let images = images.into_iter().map(|i| i.path).collect();
        let files = others
            .iter()
            .map(|f| {
                let name = zeron_proto::attachment_mentions::attachment_display_name(&f.name);
                (file_icon_asset(name), prepare_plain(ctx, name, mstyle, ctx.typo.px(mlh), ColorRole::Text, WhiteSpace::Pre))
            })
            .collect();
        let expanded = self.expanded.contains(&key);
        let more = prepare_plain(
            ctx,
            if expanded { "Show less" } else { "Show more" },
            mstyle,
            ctx.typo.px(mlh),
            ColorRole::TextSecondary,
            WhiteSpace::Pre,
        );
        RowCore {
            key,
            version: next_version(),
            kind: RowKind::User,
            entry_id: Arc::from(id),
            content: Content::User(UserBubble {
                sender,
                text,
                images,
                files,
                pending,
                not_sent,
                expanded,
                more,
                not_sent_caption: not_sent.then(|| {
                    prepare_plain(ctx, "Not sent: stopped before it ran", mstyle, ctx.typo.px(mlh), ColorRole::TextSecondary, WhiteSpace::Pre)
                }),
                resend: if not_sent { body.clone() } else { String::new() },
            }),
            copy_text: body,
        }
    }

}

/// One chip in a sent prompt: its source range, label and icon, and for an
/// image chip the link that opens its upload.
struct UserChip {
    range: std::ops::Range<usize>,
    label: String,
    icon: String,
    open: Option<String>,
}

/// The link an image chip opens: the host attachment ref, percent-encoded.
fn image_preview_link(reference: &str) -> String {
    let mut out = String::from("zeron-preview://image?ref=");
    for byte in reference.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// The chips a sent prompt's canonical links read as, like the desktop's:
/// files and folders (`zeron-file:`), skills and commands (`zeron-invoke:`),
/// attachments (`zeron-image:` / `zeron-attachment:`) and chats
/// (`zeron-chat:`), in text order.
/// `previews` pairs image chip numbers with the uploads they open.
fn user_chips(body: &str, previews: &[(u32, String)]) -> Vec<UserChip> {
    let mut chips: Vec<UserChip> = zeron_proto::file_mentions::file_mention_links(body)
        .into_iter()
        .map(|link| UserChip {
            icon: if link.is_dir { "fileicon-folders-folder".to_owned() } else { file_icon_asset(&link.path) },
            range: link.range,
            label: link.basename,
            open: None,
        })
        .collect();
    chips.extend(zeron_proto::invocation::invocation_links(body).into_iter().map(|(range, invocation)| UserChip {
        range,
        label: invocation.name().to_owned(),
        icon: if invocation.prefix() == '/' { "command" } else { "wand.and.stars" }.to_owned(),
        open: None,
    }));
    chips.extend(zeron_proto::attachment_mentions::attachment_mentions(body).into_iter().map(|mention| {
        let is_image = mention.is_image
            || zeron_proto::attachment_mentions::is_image_path(&mention.label);
        UserChip {
            range: mention.range,
            icon: if is_image { "photo".to_owned() } else { file_icon_asset(&mention.label) },
            open: previews
                .iter()
                .find(|(index, _)| is_image && *index == mention.index)
                .map(|(_, reference)| image_preview_link(reference)),
            label: mention.label,
        }
    }));
    chips.extend(zeron_proto::chat_mentions::chat_mention_links(body).into_iter().map(|link| UserChip {
        range: link.range,
        label: link.title,
        icon: "bubble.left".to_owned(),
        open: Some(format!("zeron://open/chat/{}", link.chat_id)),
    }));
    chips.sort_by_key(|chip| chip.range.start);
    // Links never nest; drop any overlap rather than paint two chips at once.
    let mut end = 0;
    chips.retain(|chip| {
        let keep = chip.range.start >= end;
        if keep {
            end = chip.range.end;
        }
        keep
    });
    chips
}

/// A linked piece of a sent prompt, in text order.
enum UserLink {
    Chip(UserChip),
    /// A bare `http(s)://` URL, linked as in agent replies.
    Url(std::ops::Range<usize>),
}

/// User prompt text with its canonical links shown as atomic chips (the
/// desktop's soft pill with an icon well, the label in the body font), and its
/// bare URLs as tappable links.
#[allow(clippy::too_many_arguments)]
fn prepare_user_text(
    ctx: &mut Ctx,
    body: &str,
    style: super::style::Resolved,
    link_style: super::style::Resolved,
    lh: f32,
    previews: &[(u32, String)],
) -> PText {
    let chips = user_chips(body, previews);
    let urls: Vec<_> = zeron_markdown::bare_urls(body)
        .into_iter()
        .filter(|url| {
            !chips
                .iter()
                .any(|chip| chip.range.start < url.end && url.start < chip.range.end)
        })
        .collect();
    if chips.is_empty() && urls.is_empty() {
        return prepare_plain(ctx, body, style, lh, ColorRole::Text, WhiteSpace::PreWrap);
    }
    let mut pieces: Vec<UserLink> = chips
        .into_iter()
        .map(UserLink::Chip)
        .chain(urls.into_iter().map(UserLink::Url))
        .collect();
    pieces.sort_by_key(|piece| match piece {
        UserLink::Chip(chip) => chip.range.start,
        UserLink::Url(range) => range.start,
    });
    // The pill sits two points inside the line box, centered like the
    // desktop's; its icon well is the pill's height less a point each side.
    let chip_h = lh - ctx.typo.px(4.0);
    let chip_pad = (1.0 + (chip_h - 2.0) + ctx.typo.px(5.0), ctx.typo.px(6.0));
    let mut text = String::with_capacity(body.len());
    let mut spans = Vec::new();
    let mut paints = Vec::new();
    let mut badges = Vec::new();
    let mut links = Vec::new();
    let mut at = 0;
    // Returns the index of the span pushed for a non-empty piece.
    let mut push = |text: &mut String,
                    piece: &str,
                    url: bool,
                    pad: (f32, f32),
                    atomic: bool,
                    link: Option<u16>| {
        if piece.is_empty() {
            return None;
        }
        let start = text.len();
        text.push_str(piece);
        spans.push(zeron_text::Span {
            range: start..text.len(),
            style: if url { link_style.id } else { style.id },
            pad_start: pad.0,
            pad_end: pad.1,
            atomic,
            inline_box: None,
        });
        paints.push(super::markdown::SpanPaint {
            color: if url {
                ColorRole::Link
            } else {
                ColorRole::Text
            },
            decoration: super::display::Decoration::None,
            link,
            chip: false,
        });
        Some(spans.len() - 1)
    };
    let mut link = |url: String| {
        links.push(url);
        (links.len() - 1) as u16
    };
    for piece in pieces {
        match piece {
            UserLink::Chip(chip) => {
                push(
                    &mut text,
                    &body[at..chip.range.start],
                    false,
                    (0.0, 0.0),
                    false,
                    None,
                );
                let open = chip.open.map(&mut link);
                if let Some(span) = push(&mut text, &chip.label, false, chip_pad, true, open) {
                    badges.push((span, chip.icon));
                }
                at = chip.range.end;
            }
            UserLink::Url(range) => {
                push(
                    &mut text,
                    &body[at..range.start],
                    false,
                    (0.0, 0.0),
                    false,
                    None,
                );
                let open = link(body[range.clone()].to_owned());
                push(
                    &mut text,
                    &body[range.clone()],
                    true,
                    (0.0, 0.0),
                    false,
                    Some(open),
                );
                at = range.end;
            }
        }
    }
    push(
        &mut text,
        &body[at..],
        false,
        (0.0, 0.0),
        false,
        None,
    );
    let p = zeron_text::prepare(
        &ctx.typo.book,
        ctx.cache,
        &text,
        &spans,
        &zeron_text::PrepareOptions {
            white_space: WhiteSpace::PreWrap,
            overflow_wrap: zeron_text::OverflowWrap::Anywhere,
            ..Default::default()
        },
    );
    PText {
        p,
        lh,
        base: super::style::baseline(lh, style),
        paints,
        links,
        chip: ((lh - chip_h) / 2.0, chip_h),
        badges,
        marks: Vec::new(),
        math: Vec::new(),
    }
}

fn chip_row(ctx: &mut Ctx, entry_id: &str, part_id: &str, icon: &'static str, color: ColorRole, text: &str, white_space: WhiteSpace) -> RowCore {
    let (size, lh) = TYPE.small;
    let style = ctx.typo.style(Family::Sans, Weight::Medium, false, size);
    let lh = ctx.typo.px(lh);
    RowCore {
        key: row_key(&format!("{entry_id}#{part_id}")),
        version: next_version(),
        kind: RowKind::Chip,
        entry_id: Arc::from(entry_id),
        content: Content::Chip(Chip {
            icon,
            color,
            text: prepare_plain(ctx, text, style, lh, if color == ColorRole::Danger { ColorRole::Danger } else { ColorRole::TextSecondary }, white_space),
        }),
        copy_text: text.to_owned(),
    }
}

fn notice_row(ctx: &mut Ctx, entry_id: &str, part_id: &str, message: &str) -> RowCore {
    let (size, lh) = TYPE.small;
    let style = ctx.typo.style(Family::Sans, Weight::Medium, false, size);
    let lh = ctx.typo.px(lh);
    let action = zeron_proto::run_errors::provider_problem(message).map(|problem| ("sign-in", problem.action_label()));
    RowCore {
        key: row_key(&format!("{entry_id}#{part_id}")),
        version: next_version(),
        kind: RowKind::Notice,
        entry_id: Arc::from(entry_id),
        content: Content::Notice(Notice {
            text: prepare_plain(ctx, message, style, lh, ColorRole::DangerSoft, WhiteSpace::Normal),
            action,
        }),
        copy_text: message.to_owned(),
    }
}

fn delegated_lead(kind: zeron_proto::delegation::DelegatingKind, failed: bool) -> &'static str {
    use zeron_proto::delegation::DelegatingKind;
    match (kind, failed) {
        (DelegatingKind::Subagents, false) => "Delegated to",
        (DelegatingKind::Subagents, true) => "Couldn't delegate to",
        (DelegatingKind::Chats, false) => "Started",
        (DelegatingKind::Chats, true) => "Couldn't start",
        (DelegatingKind::Message, false) => "Message to",
        (DelegatingKind::Message, true) => "Couldn't message",
    }
}

/// A chat work was handed to: its title as the workspace lists it (else as it
/// was called) and its provider's mark, which opens it.
#[allow(clippy::too_many_arguments)]
fn delegated_row_core(
    ctx: &mut Ctx,
    entry_id: &str,
    part: &str,
    lead: &str,
    chat: Option<&String>,
    one: &zeron_proto::delegation::Delegating,
    pending: bool,
    workspace: Option<&WorkspaceSnapshot>,
) -> RowCore {
    let listed = chat.map(|chat| recipient_chat(chat, workspace));
    let opens = listed.as_ref().and_then(|(_, _, id)| id.clone());
    let called = one.title.clone();
    let (title, harness) = match listed {
        Some((title, harness, Some(_))) => (title, harness),
        _ => (called.unwrap_or_else(|| "a subagent".into()), one.harness.clone()),
    };
    // How its chat stands, said where it's worth saying (the desktop's word
    // after a delegated row's name): it's at work, it needs the person, or
    // it failed. Done says nothing.
    let note = opens.as_deref().and_then(|id| delegated_state(id, workspace));
    let copy = match note {
        Some((word, _)) => format!("{lead} {title} · {word}"),
        None => format!("{lead} {title}"),
    };
    RowCore {
        key: row_key(&format!("{entry_id}#{part}")),
        version: next_version(),
        kind: RowKind::Markdown,
        entry_id: Arc::from(entry_id),
        content: Content::Caption {
            text: chat_caption_with(ctx, lead, &title, harness.as_deref(), opens.as_deref(), note),
            pending,
        },
        copy_text: copy,
    }
}

/// A chat work was handed to, as it stands now: a word and its ink, or
/// nothing once it's done (or isn't listed).
fn delegated_state(chat: &str, workspace: Option<&WorkspaceSnapshot>) -> Option<(&'static str, ColorRole)> {
    let row = workspace?.session(chat)?;
    match row.indicator {
        zeron_proto::ChatIndicator::Working | zeron_proto::ChatIndicator::Waiting => Some(("Working", ColorRole::TextTertiary)),
        zeron_proto::ChatIndicator::AwaitingInput => Some(("Needs you", ColorRole::Warning)),
        zeron_proto::ChatIndicator::Errored => Some(("Failed", ColorRole::Danger)),
        zeron_proto::ChatIndicator::Completed | zeron_proto::ChatIndicator::Idle => None,
    }
}

fn ask_row(ctx: &mut Ctx, entry_id: &str, part_id: &str, asked: &zeron_proto::agent_messages::AskedHuman, state: PromptCard) -> RowCore {
    let (size, lh) = TYPE.small;
    let lh = ctx.typo.px(lh);
    let medium = ctx.typo.style(Family::Sans, Weight::Medium, false, size);
    let regular = ctx.typo.style(Family::Sans, Weight::Regular, false, size);
    let open = matches!(state, PromptCard::Open { .. });
    let chosen = match &state {
        PromptCard::Answered(answer) => Some(answer.as_str()),
        _ => None,
    };
    let footer = match &state {
        // A typed answer is on no option, so it is spelled out.
        PromptCard::Answered(answer) if !asked.options.iter().any(|o| o == answer) => Some(format!("You answered: {answer}")),
        PromptCard::Closed(why) => Some((*why).to_owned()),
        _ => None,
    };
    let options = asked
        .options
        .iter()
        .map(|option| {
            let picked = chosen == Some(option.as_str());
            let line = if picked { format!("✓ {option}") } else { format!("• {option}") };
            let color = if picked { ColorRole::Text } else { ColorRole::TextSecondary };
            (option.clone(), prepare_plain(ctx, &line, if picked { medium } else { regular }, lh, color, WhiteSpace::Normal))
        })
        .collect();
    let mut copy_text = asked.question.clone();
    for option in &asked.options {
        copy_text.push_str("\n• ");
        copy_text.push_str(option);
    }
    RowCore {
        key: row_key(&format!("{entry_id}#{part_id}")),
        version: next_version(),
        kind: RowKind::Notice,
        entry_id: Arc::from(entry_id),
        content: Content::Ask(Ask {
            question: prepare_plain(ctx, &asked.question, medium, lh, if open { ColorRole::Text } else { ColorRole::TextSecondary }, WhiteSpace::Normal),
            options,
            state,
            footer: footer.map(|line| prepare_plain(ctx, &line, regular, lh, ColorRole::TextTertiary, WhiteSpace::Normal)),
        }),
        copy_text,
    }
}

/// An agent message's sender as this workspace lists it: its live title
/// (the header's for an untitled or unlisted chat), its provider, and
/// whether it is listed (and so opens).
fn sender_chat(sender: &zeron_proto::agent_messages::AgentSender, workspace: Option<&WorkspaceSnapshot>) -> (String, Option<String>, bool) {
    let row = workspace.and_then(|ws| ws.session(&sender.chat_id));
    let title = row
        .filter(|row| row.has_title)
        .map(|row| row.title.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|title| !title.is_empty())
        .unwrap_or_else(|| sender.title.clone());
    (title, row.and_then(|row| row.harness.clone()).filter(|h| !h.is_empty()), row.is_some())
}

/// The chat a message this agent sent went to, as this workspace lists it:
/// its title (the call's own key when unlisted), its provider, and its id
/// when listed (and so it opens).
/// What a started-chat line names: the live title when the workspace lists
/// the chat (and so the line opens it), otherwise the label the call itself
/// named. Same words as the desktop caption: no status suffix.
fn started_caption(chat: &zeron_proto::agent_messages::StartedChat, workspace: Option<&WorkspaceSnapshot>) -> (String, Option<String>, Option<String>) {
    let Some(id) = chat.chat_id.as_deref() else {
        return (chat.label.clone(), None, None);
    };
    let (title, harness, open) = recipient_chat(id, workspace);
    match open {
        Some(open) => (title, harness, Some(open)),
        None => (chat.label.clone(), None, None),
    }
}

fn recipient_chat(key: &str, workspace: Option<&WorkspaceSnapshot>) -> (String, Option<String>, Option<String>) {
    let row = workspace.and_then(|ws| {
        let chats: Vec<(&str, Option<&str>)> = ws
            .sessions
            .values()
            .map(|row| (row.id.as_str(), row.has_title.then_some(row.title.as_str())))
            .collect();
        ws.session(zeron_proto::agent_messages::resolve_chat_key(key, &chats)?)
    });
    let Some(row) = row else {
        return (key.split_whitespace().collect::<Vec<_>>().join(" "), None, None);
    };
    let title = Some(row.title.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|title| row.has_title && !title.is_empty())
        .unwrap_or_else(|| row.id.chars().take(8).collect());
    (title, row.harness.clone().filter(|h| !h.is_empty()), Some(row.id.clone()))
}

/// `Message from [mark] Chat`, the desktop's caption over an agent-sent
/// bubble: the sending chat's provider mark (a chat glyph when unknown) and
/// title, which opens that chat when the workspace lists it.
fn sender_caption(ctx: &mut Ctx, sender: &zeron_proto::agent_messages::AgentSender, workspace: Option<&WorkspaceSnapshot>) -> PText {
    let (title, harness, known) = sender_chat(sender, workspace);
    chat_caption(ctx, "Message from", &title, harness.as_deref(), known.then_some(sender.chat_id.as_str()))
}

/// `{lead} [mark] Chat`: a muted one-line caption over a message between
/// chats, the chat's provider mark (a chat glyph when unknown) beside its
/// title, which opens chat `open`.
fn chat_caption(ctx: &mut Ctx, lead: &str, title: &str, harness: Option<&str>, open: Option<&str>) -> PText {
    chat_caption_with(ctx, lead, title, harness, open, None)
}

/// [`chat_caption`], then ` · {note}` in its own ink (how the chat stands).
fn chat_caption_with(
    ctx: &mut Ctx,
    lead: &str,
    title: &str,
    harness: Option<&str>,
    open: Option<&str>,
    note: Option<(&str, ColorRole)>,
) -> PText {
    let (size, lh) = TYPE.small;
    let regular = ctx.typo.style(Family::Sans, Weight::Regular, false, size);
    let medium = ctx.typo.style(Family::Sans, Weight::Medium, false, size);
    let lh = ctx.typo.px(lh);
    let mark = ctx.typo.px(14.0);
    // The mark rides a zero-width word joiner's padding, with a space on
    // either side, so it sits as far from the title as from the lead.
    let mut text = format!("{lead} \u{2060} {title}");
    let split = lead.len() + 1;
    let named = text.len();
    if let Some((word, _)) = note {
        text.push_str(" · ");
        text.push_str(word);
    }
    let mut spans = vec![
        zeron_text::Span { range: 0..split, style: regular.id, pad_start: 0.0, pad_end: 0.0, atomic: false, inline_box: None },
        zeron_text::Span { range: split..named, style: medium.id, pad_start: mark + 4.0, pad_end: 0.0, atomic: false, inline_box: None },
    ];
    if note.is_some() {
        spans.push(zeron_text::Span { range: named..text.len(), style: regular.id, pad_start: 0.0, pad_end: 0.0, atomic: false, inline_box: None });
    }
    let icon = harness.map_or_else(|| "bubble.left".to_owned(), |h| format!("brand:{h}"));
    // One link (one tap target, one accessibility element): the chat.
    let paint_in = |color, link| super::markdown::SpanPaint { color, decoration: super::display::Decoration::None, link, chip: false };
    let paint = |link| paint_in(ColorRole::TextSecondary, link);
    let mut paints = vec![paint(None), paint(open.map(|_| 0))];
    if let Some((_, ink)) = note {
        paints.push(paint_in(ink, None));
    }
    let p = zeron_text::prepare(
        &ctx.typo.book,
        ctx.cache,
        &text,
        &spans,
        &zeron_text::PrepareOptions { white_space: WhiteSpace::Pre, ..Default::default() },
    );
    PText {
        p,
        lh,
        base: super::style::baseline(lh, regular),
        paints,
        links: open.map(|id| format!("{OPEN_CHAT_SCHEME}://open?id={id}")).into_iter().collect(),
        chip: (0.0, 0.0),
        badges: Vec::new(),
        marks: vec![(1, icon, ColorRole::TextSecondary)],
        math: Vec::new(),
    }
}

/// The provider-switch seam: "Switched from [logo] to [logo]", each
/// provider by its logo alone (its name stays in the copied text). A seam
/// written without harness ids names them instead.
fn switch_row(ctx: &mut Ctx, entry_id: &str, part_id: &str, from: (&str, Option<&str>), to: (&str, Option<&str>)) -> RowCore {
    let (size, lh) = TYPE.small;
    let style = ctx.typo.style(Family::Sans, Weight::Medium, false, size);
    let lh = ctx.typo.px(lh);
    let mark = ctx.typo.px(14.0);
    let mut text = String::new();
    let mut spans = Vec::new();
    let mut marks = Vec::new();
    let mut push = |text: &mut String, piece: &str, harness: Option<&str>| {
        let start = text.len();
        // A logo stands in for the name: a zero-width word joiner carries the
        // padding the logo is drawn in.
        text.push_str(if harness.is_some() { "\u{2060}" } else { piece });
        let pad = if harness.is_some() { mark + 4.0 } else { 0.0 };
        spans.push(zeron_text::Span { range: start..text.len(), style: style.id, pad_start: pad, pad_end: 0.0, atomic: harness.is_some(), inline_box: None });
        if let Some(harness) = harness {
            marks.push((
                spans.len() - 1,
                format!("brand:{harness}"),
                ColorRole::TextSecondary,
            ));
        }
    };
    push(&mut text, "Switched from ", None);
    push(&mut text, from.0, from.1.filter(|h| !h.is_empty()));
    push(&mut text, " to ", None);
    push(&mut text, to.0, to.1.filter(|h| !h.is_empty()));
    let paints = spans
        .iter()
        .map(|_| super::markdown::SpanPaint { color: ColorRole::TextSecondary, decoration: super::display::Decoration::None, link: None, chip: false })
        .collect();
    let p = zeron_text::prepare(
        &ctx.typo.book,
        ctx.cache,
        &text,
        &spans,
        &zeron_text::PrepareOptions { white_space: WhiteSpace::Normal, overflow_wrap: zeron_text::OverflowWrap::Anywhere, ..Default::default() },
    );
    let copy_text = format!("Switched from {} to {}", from.0, to.0);
    RowCore {
        key: row_key(&format!("{entry_id}#{part_id}")),
        version: next_version(),
        kind: RowKind::Chip,
        entry_id: Arc::from(entry_id),
        content: Content::Chip(Chip {
            icon: "arrow.left.arrow.right",
            color: ColorRole::TextTertiary,
            text: PText { p, lh, base: super::style::baseline(lh, style), paints, links: Vec::new(), chip: (0.0, 0.0), badges: Vec::new(), marks, math: Vec::new() },
        }),
        copy_text,
    }
}

/// The message column's width in a viewport `width` wide.
pub(crate) fn column_width(px: Px, width: f32) -> f32 {
    use geom::*;
    // Comfortable measure on iPad/landscape: cap the column, center it.
    (width - px.v(MARGIN_X) * 2.0).clamp(40.0, px.v(READING_WIDTH))
}

/// Lays out (and optionally paints) one row at `width` (full viewport width).
/// `visual` is a visual row's measured height (its slot's, read with the
/// frame's version).
pub(crate) fn place_row(
    core: &RowCore,
    gap: Gap,
    px: Px,
    width: f32,
    visual: Option<f32>,
    mut out: Option<&mut DisplayBuilder>,
) -> f32 {
    use geom::*;
    let margin = px.v(MARGIN_X);
    let cw = column_width(px, width);
    let x = ((width - cw) / 2.0).max(margin).floor();
    let top = gap.px(px);
    let body = match &core.content {
        Content::Block(b) => place(b, px, x, top, cw, out),
        Content::User(u) => place_user(u, px, x, top, cw, out),
        Content::Tools(t) => place_tools(t, px, x, top, cw, out),
        Content::Chip(c) => {
            let h = px.v(CHIP_LINE);
            if let Some(out) = out.as_deref_mut() {
                let s = px.v(16.0);
                out.widget(
                    WidgetKind::Icon { name: c.icon.into(), color: c.color },
                    (x, top + (c.text.lh - s) / 2.0 + px.v(4.0), s, s),
                    None,
                );
            }
            let th = place_text(&c.text, x + px.v(24.0), top + px.v(4.0), cw - px.v(24.0), out);
            h.max(th + px.v(8.0))
        }
        Content::Caption { text, pending } => {
            // Left-aligned like the agent's text; a long title fades.
            if let Some(out) = out.as_deref_mut() {
                let w = text.p.max_content_width().ceil().min(cw);
                let first = out.runs.len();
                place_text_lines(text, x, top, w, 1, px, out);
                if *pending {
                    for r in &mut out.runs[first..] {
                        r.color = ColorRole::TextTertiary;
                    }
                }
            }
            text.lh
        }
        Content::Notice(n) => {
            // Card: padding, the warning glyph beside the text, and the
            // action button trailing it; text and button centered on each
            // other.
            let pad = px.v(NOTICE_PAD);
            let icon = px.v(16.0);
            let gap = px.v(10.0);
            let text_x = x + pad + icon + gap;
            let button = n.action.map(|_| (px.v(NOTICE_BUTTON_W), px.v(NOTICE_BUTTON)));
            let trailing = button.map_or(0.0, |(w, _)| w + gap);
            let text_w = (cw - (text_x - x) - pad - trailing).max(px.v(40.0));
            // Measure first (no output), then paint the card under the text.
            let th = place_text(&n.text, text_x, top + pad, text_w, None);
            let body = button.map_or(th, |(_, bh)| th.max(bh));
            let h = body + pad * 2.0;
            let text_y = top + pad + (body - th) / 2.0;
            if let Some(out) = out.as_deref_mut() {
                out.fill(x, top, cw, h, px.v(14.0), ColorRole::DangerWash);
                out.widget(
                    WidgetKind::Icon { name: "exclamationmark.triangle.fill".into(), color: ColorRole::DangerSoft },
                    (x + pad, text_y + (n.text.lh - icon) / 2.0, icon, icon),
                    None,
                );
            }
            place_text(&n.text, text_x, text_y, text_w, out.as_deref_mut());
            if let (Some((action, label)), Some((bw, bh)), Some(out)) = (n.action, button, out) {
                out.widget(
                    WidgetKind::Action { action: action.into(), label: label.into() },
                    (x + cw - pad - bw, top + pad + (body - bh) / 2.0, bw, bh),
                    None,
                );
            }
            h
        }
        Content::Ask(a) => {
            // Card: the question, then the options one under another (as
            // buttons while it is open, as lines once it closed), then how
            // it ended. Measured first so the card fills under its content.
            let pad = px.v(NOTICE_PAD);
            let gap = px.v(ASK_GAP);
            let inner = cw - pad * 2.0;
            let item_id = match &a.state {
                PromptCard::Open { item_id } => Some(item_id.as_str()),
                _ => None,
            };
            let button_h = px.v(ASK_BUTTON);
            let mut h = pad + place_text(&a.question, x + pad, top + pad, inner, None) + gap;
            let options_h: f32 = match item_id {
                // One more button for "Other…".
                Some(_) => (a.options.len() + 1) as f32 * (button_h + gap) - gap,
                None => a.options.iter().map(|(_, line)| place_text(line, x + pad, 0.0, inner, None)).sum(),
            };
            h += options_h;
            if let Some(footer) = &a.footer {
                h += gap + place_text(footer, x + pad, 0.0, inner, None);
            }
            h += pad;
            if let Some(out) = out {
                out.fill(x, top, cw, h, px.v(14.0), ColorRole::ChipBackground);
                let mut y = top + pad;
                y += place_text(&a.question, x + pad, y, inner, Some(&mut *out)) + gap;
                match item_id {
                    Some(item_id) => {
                        for (option, _) in &a.options {
                            out.widget(
                                WidgetKind::Action { action: ANSWER_ACTION.into(), label: option.clone() },
                                (x + pad, y, inner, button_h),
                                Some(format!("{item_id}\n{option}")),
                            );
                            y += button_h + gap;
                        }
                        out.widget(
                            WidgetKind::Action { action: ANSWER_OTHER_ACTION.into(), label: "Other…".into() },
                            (x + pad, y, inner, button_h),
                            Some(item_id.to_owned()),
                        );
                    }
                    None => {
                        for (_, line) in &a.options {
                            y += place_text(line, x + pad, y, inner, Some(&mut *out));
                        }
                        if let Some(footer) = &a.footer {
                            place_text(footer, x + pad, y + gap, inner, Some(&mut *out));
                        }
                    }
                }
            }
            h
        }
        Content::Image { reference } => {
            let side = px.v(IMAGE).min(cw);
            if let Some(out) = out {
                out.fill(x, top, side, side, px.v(14.0), ColorRole::ChipBackground);
                out.widget(WidgetKind::Image { reference: reference.clone() }, (x, top, side, side), None);
            }
            side
        }
        Content::Visual(slot) => {
            // Until its worker has measured it: the loading line.
            let h = visual.unwrap_or(px.v(VISUAL_LOADING));
            if let Some(out) = out {
                out.widget(WidgetKind::Visual { id: slot.id.clone() }, (x, top, cw, h), None);
            }
            h
        }
        Content::Working { since_ms, streaming } => {
            let h = px.v(WORKING);
            if let Some(out) = out {
                out.widget(
                    WidgetKind::Working {
                        since_ms: *since_ms,
                        streaming: *streaming,
                    },
                    (x, top, cw, h),
                    None,
                );
            }
            h
        }
    };
    top + body
}

/// Draw at most `max_lines` of `t`; returns the drawn height. Overflow
/// fades instead of cutting: a one-line slot keeps the line unwrapped and
/// fades it out at the slot's right edge; a multi-line slot fades its last
/// visible line downward.
pub(crate) fn place_text_lines(t: &PText, x: f32, y: f32, width: f32, max_lines: usize, px: Px, out: &mut DisplayBuilder) -> f32 {
    let runs_before = out.runs.len();
    if max_lines == 1 && t.p.max_content_width() > width {
        // One unwrapped line; runs starting past the slot are dropped, the
        // straddling one is clipped by the fade.
        place_text(t, x, y, t.p.max_content_width() + 1.0, Some(out));
        let limit = x + width;
        let first_baseline = y + t.base;
        let mut i = runs_before;
        while i < out.runs.len() {
            let r = &out.runs[i];
            if r.x >= limit || r.baseline > first_baseline + 0.5 {
                out.runs.remove(i);
            } else {
                i += 1;
            }
        }
        out.links.retain(|l| l.x < limit && l.y < y + t.lh);
        let fw = px.v(geom::FADE).min(width);
        out.fade(limit - fw, y, fw, t.lh, FadeEdge::Trailing);
        return t.lh;
    }
    let h = place_text(t, x, y, width, Some(out));
    let limit = y + max_lines as f32 * t.lh;
    if h > max_lines as f32 * t.lh {
        out.runs.truncate(runs_before + out.runs[runs_before..].iter().take_while(|r: &&TextRun| r.baseline < limit).count());
        out.links.retain(|l| l.y < limit);
        out.fade(x, limit - t.lh, width, t.lh, FadeEdge::Bottom);
        return max_lines as f32 * t.lh;
    }
    h
}

fn place_user(u: &UserBubble, px: Px, x: f32, y: f32, cw: f32, out: Option<&mut DisplayBuilder>) -> f32 {
    use geom::*;
    if let Some(caption) = u.sender.as_ref().filter(|_| !u.expanded) {
        return agent_line::place_folded(u, caption, px, x, y, cw, out);
    }
    let pad_x = px.v(BUBBLE_PAD_X);
    let pad_y = px.v(BUBBLE_PAD_Y);
    let max_w = (cw * 0.86).max(cw - px.v(56.0)).min(cw);
    let text_w = (max_w - pad_x * 2.0).max(20.0);
    let stats = u.text.p.stats(text_w);
    // An agent's message always folds back to its line.
    let folds = stats.line_count > BUBBLE_FOLD_LINES || u.sender.is_some();
    let shown = if folds && !u.expanded { BUBBLE_FOLD_SHOW } else { stats.line_count };
    let text_h = shown as f32 * u.text.lh;
    let more_h = if folds { u.more.lh + px.v(4.0) } else { 0.0 };
    let bubble_w = if folds { max_w } else { stats.max_line_width.ceil() + pad_x * 2.0 };
    let bubble_h = if stats.line_count == 0 { 0.0 } else { text_h + more_h + pad_y * 2.0 };
    let side = px.v(THUMB);
    let gap = px.v(6.0);
    let pill_h = px.v(FILE_PILL);
    // Thumbnails row, then one pill per file, stacked above the bubble.
    let files_y = if u.images.is_empty() { 0.0 } else { side + gap };
    let attach_h = (files_y + u.files.len() as f32 * (pill_h + gap) - gap).max(0.0);
    let thumbs_h = if attach_h > 0.0 { attach_h + if bubble_h > 0.0 { px.v(8.0) } else { 0.0 } } else { 0.0 };
    let caption_h = u.sender.as_ref().map_or(0.0, |c| c.lh + px.v(CAPTION_GAP));
    let foot_h = u.not_sent_caption.as_ref().map_or(0.0, |c| c.lh + px.v(6.0) + px.v(28.0));
    let h = caption_h + thumbs_h + bubble_h + foot_h;
    let Some(out) = out else { return h };
    // The sender caption, right-aligned over everything and never wider than
    // the bubble under it; a long title fades.
    if let Some(caption) = &u.sender {
        let under = if bubble_h > 0.0 { bubble_w } else { max_w };
        let cw_caption = caption.p.max_content_width().ceil().min(under);
        place_text_lines(caption, x + cw - cw_caption, y, cw_caption, 1, px, out);
    }
    let y = y + caption_h;
    // Thumbnails right-aligned above the bubble.
    let mut tx = x + cw - side;
    for img in u.images.iter().rev() {
        out.fill(tx, y, side, side, px.v(12.0), ColorRole::ChipBackground);
        out.widget(WidgetKind::Image { reference: img.clone() }, (tx, y, side, side), None);
        tx -= side + gap;
    }
    // Files: right-aligned icon + name pills; long names fade at the edge.
    let is = px.v(16.0);
    let inset = px.v(10.0) + is + px.v(8.0);
    let chrome = inset + px.v(12.0);
    let name_w = (max_w - chrome).max(1.0);
    let mut fy = y + files_y;
    for (icon, name) in &u.files {
        let pw = chrome + name.p.max_content_width().ceil().min(name_w);
        let fx = x + cw - pw;
        out.fill(fx, fy, pw, pill_h, px.v(12.0), ColorRole::ChipBackground);
        out.widget(WidgetKind::Icon { name: icon.clone(), color: ColorRole::TextSoft }, (fx + px.v(10.0), fy + (pill_h - is) / 2.0, is, is), None);
        place_text_lines(name, fx + inset, fy + (pill_h - name.lh) / 2.0, name_w, 1, px, out);
        fy += pill_h + gap;
    }
    if bubble_h > 0.0 {
        let bx = x + cw - bubble_w;
        let by = y + thumbs_h;
        out.fill(bx, by, bubble_w, bubble_h, px.v(BUBBLE_RADIUS).min(bubble_h / 2.0), ColorRole::UserBubble);
        place_text_lines(&u.text, bx + pad_x, by + pad_y, text_w, shown, px, out);
        if folds {
            let my = by + pad_y + text_h + px.v(4.0);
            let mw = u.more.p.max_content_width();
            place_text(&u.more, bx + pad_x, my, mw + 1.0, Some(out));
            out.widget(WidgetKind::Disclosure { expanded: u.expanded }, (bx, my - px.v(8.0), bubble_w, u.more.lh + px.v(16.0)), None);
        }
        if u.pending || u.not_sent {
            // Faded until the host echoes it, or dimmed because Stop cancelled
            // it before it ran.
            for r in out.runs.iter_mut().rev().take_while(|r| r.baseline >= by) {
                r.color = ColorRole::TextSecondary;
            }
        }
        if let Some(caption) = &u.not_sent_caption {
            let fy = by + bubble_h + px.v(6.0);
            let cw_cap = caption.p.max_content_width().ceil().min(cw * 0.7);
            place_text_lines(caption, x + cw - cw_cap - px.v(96.0), fy, cw_cap, 1, px, out);
            out.widget(
                WidgetKind::Action { action: "resend".into(), label: "Send again".into() },
                (x + cw - px.v(96.0), fy - px.v(4.0), px.v(96.0), px.v(28.0)),
                Some(u.resend.clone()),
            );
        }
    }
    h
}

/// Heap held by a row's prepared text (diagnostics; blocks recurse).
pub(crate) fn content_heap_bytes(content: &Content) -> usize {
    fn formula_bytes(f: &zatex::Formula) -> usize {
        f.items.capacity() * std::mem::size_of::<zatex::Item>()
    }
    // The side table itself, then each formula's items.
    fn math_bytes(t: &PText) -> usize {
        t.math.capacity() * std::mem::size_of::<(usize, zatex::Formula)>() + t.math.iter().map(|(_, f)| formula_bytes(f)).sum::<usize>()
    }
    fn block(b: &PBlock) -> usize {
        match b {
            PBlock::Text(t) | PBlock::Heading(t) => t.p.heap_bytes() + math_bytes(t),
            PBlock::Code(c) => c.body.p.heap_bytes() + c.source.len() + c.label.as_ref().map_or(0, |l| l.p.heap_bytes()),
            PBlock::Math(m) => formula_bytes(&m.formula),
            PBlock::Quote(children) => children.iter().map(block).sum(),
            PBlock::List { items, .. } => items
                .iter()
                .map(|i| i.children.iter().map(block).sum::<usize>() + i.marker.as_ref().map_or(0, |m| m.p.heap_bytes()))
                .sum(),
            PBlock::Table(t) => t.cells.iter().flatten().map(|c| c.p.heap_bytes() + math_bytes(c)).sum(),
            PBlock::Rule => 0,
        }
    }
    match content {
        Content::Block(b) => block(b),
        Content::User(u) => u.sender.as_ref().map_or(0, |c| c.p.heap_bytes()) + u.text.p.heap_bytes() + u.more.p.heap_bytes() + u.not_sent_caption.as_ref().map_or(0, |c| c.p.heap_bytes()) + u.resend.len() + u.files.iter().map(|(_, n)| n.p.heap_bytes()).sum::<usize>(),
        Content::Tools(t) => super::tools::heap_bytes(t),
        Content::Chip(c) => c.text.p.heap_bytes(),
        Content::Caption { text, .. } => text.p.heap_bytes(),
        Content::Notice(n) => n.text.p.heap_bytes(),
        Content::Ask(a) => {
            a.question.p.heap_bytes()
                + a.options.iter().map(|(label, line)| label.len() + line.p.heap_bytes()).sum::<usize>()
                + a.footer.as_ref().map_or(0, |f| f.p.heap_bytes())
        }
        Content::Image { reference } => reference.len(),
        Content::Working { .. } | Content::Visual(_) => 0,
    }
}
