//! Analytic transcript layout.
//!
//! A [`TranscriptView`] owns one worker thread holding fonts, width caches,
//! incremental parsers and row caches. Inputs (session snapshots, viewport
//! width, disclosure toggles) are coalesced; each pass publishes an immutable
//! [`LayoutFrame`] — exact row heights and prefix-sum offsets — then pings the
//! platform. Platforms query frames from any thread without locks: visible
//! ranges are a binary search, display lists are built on demand from the
//! frame's prepared rows (pure arithmetic, no measurement).

pub mod display;
pub(crate) mod markdown;
pub(crate) mod file_icons;
pub(crate) mod pr_marks;
mod rows;
pub(crate) mod style;
mod tools;

use std::collections::HashMap;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::Instant;

use zeron_doc::parts::MessagePart;
use zeron_doc::parts::MessageStatus;
use zeron_doc::schema::{MessageRole, SessionMessageEntry};
use zeron_text::WidthCache;

use display::{DisplayBuilder, MathFace, RowDisplay};
use markdown::{Ctx, MathFailures, MathSettings, Px};
pub use crate::client_ffi::TranscriptDensity;
pub use rows::{PendingUser, RowKind, TranscriptInput};
use rows::{Gap, Placed, RowBuilder, RowCore, place_row};
pub use style::{FaceRole, StyleDesc};
use style::Typography;

/// Measures text the bundled faces can't render (emoji, CJK…) with the
/// platform's own text engine — pretext's "browser as ground truth".
/// Self-describing (face, size, ligatures) because style ids are per-view.
#[uniffi::export(with_foreign)]
pub trait PlatformMeasurer: Send + Sync {
    fn measure(&self, face: FaceRole, size: f32, ligatures: bool, text: String) -> f32;
    /// Lay `text` out as one run and return one advance per Unicode scalar
    /// (a cluster's width on its first scalar, zero on the rest), so fallback
    /// fonts and kerning chosen *in context* match what the engine draws.
    /// Empty = unsupported.
    fn measure_run(&self, face: FaceRole, size: f32, ligatures: bool, text: String) -> Vec<f32>;
}

/// Maps a view's style ids back to font descriptions for the platform.
struct MeasurerBridge {
    platform: Arc<dyn PlatformMeasurer>,
    styles: Arc<Mutex<HashMap<u16, StyleDesc>>>,
}

impl zeron_text::FallbackMeasurer for MeasurerBridge {
    fn measure(&self, style: zeron_text::StyleId, text: &str) -> f32 {
        let Some(desc) = self.styles.lock().unwrap().get(&style.0).cloned() else {
            return 0.0;
        };
        self.platform.measure(desc.face, desc.size, desc.ligatures, text.to_owned())
    }

    fn measure_run(&self, style: zeron_text::StyleId, text: &str, advances: &mut Vec<f32>) -> bool {
        let Some(desc) = self.styles.lock().unwrap().get(&style.0).cloned() else {
            return false;
        };
        let run = self.platform.measure_run(desc.face, desc.size, desc.ligatures, text.to_owned());
        if run.len() != text.chars().count() {
            return false;
        }
        advances.extend(run);
        true
    }
}

/// Faces and fallback measurement for one layout thread (a transcript, a
/// visual).
pub(crate) fn typography(text: &TextSystem) -> Typography {
    let styles = Arc::new(Mutex::new(HashMap::new()));
    let fallback = text.measurer.clone().map(|platform| {
        Arc::new(MeasurerBridge {
            platform,
            styles: styles.clone(),
        }) as Arc<dyn zeron_text::FallbackMeasurer>
    });
    Typography::new(&text.faces, fallback, styles)
}

#[derive(uniffi::Record)]
pub struct FaceData {
    pub role: FaceRole,
    pub bytes: Vec<u8>,
}

/// Registered faces + fallback measurer, shared by every transcript.
#[derive(uniffi::Object)]
pub struct TextSystem {
    /// Leaked once here: every transcript and visual measures with the same
    /// bytes (a font book holds its faces for the process).
    faces: Vec<(FaceRole, &'static [u8])>,
    measurer: Option<Arc<dyn PlatformMeasurer>>,
}

#[uniffi::export]
impl TextSystem {
    #[uniffi::constructor]
    pub fn new(faces: Vec<FaceData>, measurer: Option<Arc<dyn PlatformMeasurer>>) -> Arc<Self> {
        Arc::new(Self {
            faces: faces
                .into_iter()
                .map(|f| (f.role, &*Box::leak(f.bytes.into_boxed_slice())))
                .collect(),
            measurer,
        })
    }
}

/// Frame-ready notifications (called on the layout thread).
#[uniffi::export(with_foreign)]
pub trait LayoutListener: Send + Sync {
    fn frame_ready(&self, revision: u64);
}

/// A row's position in a frame.
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct RowPlacement {
    pub index: u32,
    pub key: u64,
    /// Changes whenever the row's painted content may change (not its width).
    pub version: u64,
    pub y: f32,
    pub height: f32,
    pub kind: RowKind,
}

struct FrameRow {
    core: Arc<RowCore>,
    gap: Gap,
    y: f32,
    height: f32,
    /// A visual's measured-height epoch when the frame was built.
    epoch: u64,
    /// The visual's height this frame was measured with (painted the same).
    visual: Option<f32>,
}

impl FrameRow {
    fn version(&self) -> u64 {
        self.core.version ^ ((self.gap as u64 + 1) << 58) ^ self.epoch.wrapping_mul(0x9e37_79b9_7f4a_7c15)
    }
}

/// Whether a transcript row can be forked from (context menus).
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum RowForkState {
    /// Completed assistant message; fork through `entry_id`.
    Available { entry_id: String },
    /// Assistant message still streaming; offer disabled with a hint.
    Streaming,
}

/// An immutable, fully measured transcript at one width.
#[derive(uniffi::Object)]
pub struct LayoutFrame {
    revision: u64,
    width: f32,
    scale: f32,
    rows: Vec<FrameRow>,
    total: f32,
    styles: Arc<Vec<StyleDesc>>,
    index: OnceLock<HashMap<u64, u32>>,
    fork_states: HashMap<Arc<str>, RowForkState>,
    /// Worker time for the pass that produced this frame (µs).
    build_micros: u64,
}

#[uniffi::export]
impl LayoutFrame {
    pub fn revision(&self) -> u64 {
        self.revision
    }
    pub fn width(&self) -> f32 {
        self.width
    }
    pub fn total_height(&self) -> f32 {
        self.total
    }
    pub fn row_count(&self) -> u32 {
        self.rows.len() as u32
    }
    pub fn build_micros(&self) -> u64 {
        self.build_micros
    }
    pub fn styles(&self) -> Vec<StyleDesc> {
        self.styles.as_ref().clone()
    }
    pub fn style_count(&self) -> u32 {
        self.styles.len() as u32
    }

    /// Approximate heap held by prepared text across all rows (diagnostics).
    pub fn prepared_heap_bytes(&self) -> u64 {
        self.rows.iter().map(|r| rows::content_heap_bytes(&r.core.content) as u64).sum()
    }

    /// Rows intersecting `[y0, y1)`.
    pub fn rows_in(&self, y0: f32, y1: f32) -> Vec<RowPlacement> {
        let start = self.rows.partition_point(|r| r.y + r.height <= y0);
        self.rows[start..]
            .iter()
            .take_while(|r| r.y < y1)
            .enumerate()
            .map(|(i, r)| self.placement_of(start + i, r))
            .collect()
    }

    pub fn placement(&self, index: u32) -> Option<RowPlacement> {
        self.rows.get(index as usize).map(|r| self.placement_of(index as usize, r))
    }

    pub fn index_of(&self, key: u64) -> Option<u32> {
        self.index
            .get_or_init(|| self.rows.iter().enumerate().map(|(i, r)| (r.core.key, i as u32)).collect())
            .get(&key)
            .copied()
    }

    /// Index of the first row laid out for transcript entry `entry_id` (a
    /// message's rows are contiguous, so this is where it starts).
    pub fn index_of_entry(&self, entry_id: String) -> Option<u32> {
        self.rows
            .iter()
            .position(|r| &*r.core.entry_id == entry_id.as_str())
            .map(|i| i as u32)
    }

    /// Index of the row containing `y` (clamped).
    pub fn index_at(&self, y: f32) -> Option<u32> {
        if self.rows.is_empty() {
            return None;
        }
        let i = self.rows.partition_point(|r| r.y + r.height <= y);
        Some(i.min(self.rows.len() - 1) as u32)
    }

    pub fn display(&self, index: u32) -> Option<RowDisplay> {
        let r = self.rows.get(index as usize)?;
        let mut out = DisplayBuilder::default();
        let height = place_row(&r.core, r.gap, Px(self.scale), self.width, r.visual, Some(&mut out));
        debug_assert!((height - r.height).abs() < 0.01, "paint/measure divergence");
        Some(RowDisplay {
            key: r.core.key,
            version: r.version(),
            width: self.width,
            height: r.height,
            text: out.text,
            runs: out.runs,
            glyphs: out.glyphs,
            boxes: out.boxes,
            links: out.links,
            scrollers: out.scrollers,
            fades: out.fades,
            widgets: out.widgets,
            copy_text: r.core.copy_text.clone(),
        })
    }

    /// The whole transcript as markdown-ish plain text (Copy Transcript).
    pub fn plain_text(&self) -> String {
        let mut out = String::new();
        let mut last: Option<&str> = None;
        for r in &self.rows {
            if r.core.copy_text.is_empty() {
                continue;
            }
            if !out.is_empty() {
                out.push_str(if last == Some(&*r.core.entry_id) { "\n\n" } else { "\n\n---\n\n" });
            }
            out.push_str(&r.core.copy_text);
            last = Some(&r.core.entry_id);
        }
        out
    }

    /// Copyable text of the whole message owning `index` (context menus).
    pub fn message_text(&self, index: u32) -> Option<String> {
        let entry = &self.rows.get(index as usize)?.core.entry_id;
        let parts: Vec<&str> = self
            .rows
            .iter()
            .filter(|r| &r.core.entry_id == entry && !r.core.copy_text.is_empty())
            .map(|r| r.core.copy_text.as_str())
            .collect();
        Some(parts.join("\n\n"))
    }

    /// Whether the message owning `index` can be forked from (context menus).
    pub fn fork_state(&self, index: u32) -> Option<RowForkState> {
        let entry = &self.rows.get(index as usize)?.core.entry_id;
        if entry.is_empty() {
            return None;
        }
        self.fork_states.get(entry).cloned()
    }
}

impl LayoutFrame {
    fn placement_of(&self, index: usize, r: &FrameRow) -> RowPlacement {
        RowPlacement {
            index: index as u32,
            key: r.core.key,
            version: r.version(),
            y: r.y,
            height: r.height,
            kind: r.core.kind,
        }
    }

    fn empty() -> Self {
        Self {
            revision: 0,
            width: 0.0,
            scale: 1.0,
            rows: Vec::new(),
            total: 0.0,
            styles: Arc::new(Vec::new()),
            index: OnceLock::new(),
            fork_states: HashMap::new(),
            build_micros: 0,
        }
    }
}

/// Rich markdown exercising every block type (lab screen, benches, tests).
#[uniffi::export]
pub fn layout_fixture_markdown() -> String {
    FIXTURE.to_owned()
}

/// Width-cache size past which the layout worker starts a fresh one.
const WIDTH_CACHE_BUDGET: usize = 4 << 20;

pub(crate) const FIXTURE: &str = include_str!("fixture.md");

/// Rust's line breaks for `text` in one face/size at `width`, as UTF-16
/// offsets of each line start — the accuracy harness compares these with
/// CoreText's own framesetter (platform engine as ground truth).
#[uniffi::export]
pub fn debug_line_starts(text_system: Arc<TextSystem>, face: FaceRole, size: f32, width: f32, text: String) -> Vec<u32> {
    let styles = Arc::new(Mutex::new(HashMap::new()));
    let fallback = text_system.measurer.clone().map(|platform| {
        Arc::new(MeasurerBridge { platform, styles: styles.clone() }) as Arc<dyn zeron_text::FallbackMeasurer>
    });
    let mut typo = Typography::new(&text_system.faces, fallback, styles);
    let (family, weight, italic) = style::decompose(face);
    let style = typo.style(family, weight, italic, size);
    let spans = [zeron_text::Span::new(0..text.len(), style.id)];
    let p = zeron_text::prepare(
        &typo.book,
        &mut WidthCache::new(),
        &text,
        if text.is_empty() { &[] } else { &spans },
        &zeron_text::PrepareOptions {
            white_space: zeron_text::WhiteSpace::PreWrap,
            overflow_wrap: zeron_text::OverflowWrap::Anywhere,
            ..Default::default()
        },
    );
    p.lines(width).iter().map(|l| p.utf16_offset(l.range.start) as u32).collect()
}

/// A debug/demo transcript entry (markdown text), for fixtures and benches.
#[derive(Debug, Clone, uniffi::Record)]
pub struct DebugEntry {
    pub id: String,
    pub user: bool,
    pub text: String,
    pub streaming: bool,
}

enum Msg {
    Input(TranscriptInput),
    Viewport { width: f32, scale: f32 },
    Math(MathSettings),
    Density(TranscriptDensity),
    Toggle(u64),
    ToggleDetail { row: u64, detail: u64, open: bool },
    /// A visual row's height changed (its key), or visuals got a source.
    Visual(Option<u64>),
    /// A pull request's state changed what its link's mark shows.
    PrState(zeron_proto::pr::PrRef),
    /// The inbox of the Agent this chat coordinates, from its host.
    Prompts(Arc<Vec<zeron_proto::agents::InboxItem>>),
    Shutdown,
}

struct Shared {
    frame: Mutex<Arc<LayoutFrame>>,
}

/// Follows one Agent's inbox on its host while its coordinator's transcript
/// shows: a read, then the host's stream, again 3s after either fails or
/// ends. Dropping it stops.
struct PromptFollow {
    agent_id: String,
    task: tokio::task::JoinHandle<()>,
}

impl PromptFollow {
    fn start(client: zeron_client::Client, agent_id: String, tx: Sender<Msg>) -> Self {
        let id = agent_id.clone();
        let task = zeron_client::runtime::shared().spawn(async move {
            loop {
                let ended = Arc::new(tokio::sync::Notify::new());
                let read = client.agent_detail(&id).await;
                let watch = match read {
                    Ok(detail) => {
                        if tx.send(Msg::Prompts(Arc::new(detail.inbox))).is_err() {
                            return;
                        }
                        let frames = Mutex::new(tx.clone());
                        let end = ended.clone();
                        client
                            .watch_agent_detail(
                                &id,
                                move |detail| {
                                    let _ = frames.lock().unwrap().send(Msg::Prompts(Arc::new(detail.inbox)));
                                },
                                move || end.notify_one(),
                            )
                            .await
                            .ok()
                    }
                    Err(_) => None,
                };
                if watch.is_some() {
                    ended.notified().await;
                }
                drop(watch);
                tokio::time::sleep(std::time::Duration::from_secs(3)).await;
            }
        });
        Self { agent_id, task }
    }
}

impl Drop for PromptFollow {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// One transcript's layout engine.
#[derive(uniffi::Object)]
pub struct TranscriptView {
    tx: Mutex<Sender<Msg>>,
    shared: Arc<Shared>,
    /// Live session subscription (Rust→Rust; rows never cross FFI).
    watch: Mutex<Option<zeron_client::SnapshotWatch>>,
    /// A subagent's transcript being followed instead.
    subagent: Mutex<Option<crate::client_ffi::companions::SubagentFollow>>,
    /// The followed session and its client, to read again when the
    /// workspace changes (`workspace_changed`).
    followed: Mutex<Option<(Arc<crate::client_ffi::CoreClient>, zeron_client::SessionHandle)>>,
    /// The inbox of the Agent this chat coordinates, followed for its ask
    /// cards (shared with the snapshot watch, which starts it).
    prompts: Arc<Mutex<Option<PromptFollow>>>,
    visuals: Arc<crate::visual::VisualHub>,
    prs: Arc<pr_marks::PrWatcher>,
}

/// A session snapshot as layout input, with the workspace as it stands (for
/// the chats its rows name: agent messages' senders, delegated chats' state).
fn session_input(snap: &zeron_client::SessionSnapshot, client: &crate::client_ffi::CoreClient) -> TranscriptInput {
    TranscriptInput {
        entries: snap.transcript_messages(),
        pending: snap
            .pending
            .iter()
            .map(|p| PendingUser {
                id: p.message_id.clone(),
                text: p.text.clone(),
            })
            .collect(),
        working: snap.working,
        working_since_ms: snap.working_since_ms,
        streaming: snap.streaming,
        workspace: Some(client.client().workspace()),
    }
}

/// Feeds a followed subagent's transcript to the layout worker.
struct SubagentInput(Mutex<Sender<Msg>>);

impl zeron_client::SubagentSink for SubagentInput {
    fn transcript(&self, entries: Vec<Arc<SessionMessageEntry>>) {
        let live = entries.last().is_some_and(|e| e.status == Some(MessageStatus::Streaming));
        let input = TranscriptInput {
            entries,
            pending: Vec::new(),
            working: live,
            working_since_ms: None,
            streaming: live,
            workspace: None,
        };
        let _ = self.0.lock().unwrap().send(Msg::Input(input));
    }

    fn unavailable(&self, _message: String) {}
}

#[uniffi::export]
impl TranscriptView {
    #[uniffi::constructor]
    pub fn new(text: Arc<TextSystem>, listener: Arc<dyn LayoutListener>) -> Arc<Self> {
        let (tx, rx) = mpsc::channel();
        let shared = Arc::new(Shared {
            frame: Mutex::new(Arc::new(LayoutFrame::empty())),
        });
        let remeasure = Mutex::new(tx.clone());
        let visuals = Arc::new(crate::visual::VisualHub::new(
            text.clone(),
            Arc::new(move |key| {
                let _ = remeasure.lock().unwrap().send(Msg::Visual(Some(key)));
            }),
        ));
        let restyle = Mutex::new(tx.clone());
        let prs = pr_marks::PrWatcher::new(move |pr| {
            let _ = restyle.lock().unwrap().send(Msg::PrState(pr));
        });
        let worker_shared = shared.clone();
        let worker_visuals = visuals.clone();
        let worker_prs = prs.clone();
        thread::Builder::new()
            .name("zeron-layout".into())
            // Math layout recurses per nesting level; a debug build needs
            // about 1.5 MB at zatex's depth limit (see `Options::max_depth`).
            .stack_size(8 << 20)
            .spawn(move || {
                let mut worker = Worker::new(&text, worker_shared, listener, Some(worker_visuals));
                worker.prs = Some(worker_prs);
                worker.run(rx)
            })
            .expect("spawn layout thread");
        Arc::new(Self {
            tx: Mutex::new(tx),
            shared,
            watch: Mutex::new(None),
            subagent: Mutex::new(None),
            followed: Mutex::new(None),
            prompts: Arc::default(),
            visuals,
            prs,
        })
    }

    /// Where this transcript's visuals load their scripts from (the chat's
    /// host device), and the screen's pixel density for their frames. The
    /// same host answers for the pull requests its links name.
    pub fn set_visual_source(
        &self,
        client: Arc<crate::client_ffi::CoreClient>,
        device_id: String,
        pixel_scale: f32,
    ) {
        if device_id.is_empty() {
            return;
        }
        self.visuals
            .set_source(client.client().clone(), device_id.clone(), pixel_scale);
        self.prs.set_source(client.client().clone(), device_id);
        self.send(Msg::Visual(None));
    }

    /// The live visual behind a `WidgetKind::Visual` (by its visual id).
    pub fn visual(&self, id: String) -> Option<Arc<crate::visual::VisualSession>> {
        self.visuals.session(&id)
    }

    /// Follow a session's transcript: every snapshot (coalesced by the
    /// client) becomes a layout input. Returns false for an unknown chat.
    pub fn attach(&self, client: Arc<crate::client_ffi::CoreClient>, chat_id: String) -> bool {
        let Some(handle) = client.session_handle(&chat_id) else {
            return false;
        };
        let tx = Mutex::new(self.tx.lock().unwrap().clone());
        // Agent messages' senders, by their live titles (read per snapshot).
        let workspace = client.clone();
        let prompts = self.prompts.clone();
        prompts.lock().unwrap().take();
        let prompts_tx = self.tx.lock().unwrap().clone();
        let coordinator = chat_id.clone();
        let guard = handle.watch(move |snap| {
            // A coordinator's chat: its ask cards read the Agent's inbox.
            if let Some(agent) = workspace.client().agent_for_chat(&coordinator) {
                let mut follow = prompts.lock().unwrap();
                if follow.as_ref().is_none_or(|f| f.agent_id != agent.id) {
                    *follow = Some(PromptFollow::start(workspace.client().clone(), agent.id, prompts_tx.clone()));
                }
            }
            let _ = tx.lock().unwrap().send(Msg::Input(session_input(&snap, &workspace)));
        });
        *self.watch.lock().unwrap() = Some(guard);
        *self.followed.lock().unwrap() = Some((client, handle));
        true
    }

    /// The workspace changed (`WorkspaceChanged`): the followed session's
    /// rows that name other chats read them again. A delegated chat's start
    /// line says how that chat stands, which changes with the chat, not with
    /// this session. Rows whose chats didn't change are kept.
    pub fn workspace_changed(&self) {
        let Some((client, handle)) = self.followed.lock().unwrap().clone() else {
            return;
        };
        self.send(Msg::Input(session_input(&handle.snapshot(), &client)));
    }

    /// Follow a subagent's transcript, read-only: `doc_id` (spawned in
    /// `chat_id` — a chat, or a parent subagent's doc). `frozen`: it finished
    /// (its uploaded copy first). Returns false when the chat is unknown.
    pub fn attach_subagent(
        &self,
        client: Arc<crate::client_ffi::CoreClient>,
        chat_id: String,
        doc_id: String,
        frozen: bool,
    ) -> bool {
        let sink = Arc::new(SubagentInput(Mutex::new(self.tx.lock().unwrap().clone())));
        let follow = crate::client_ffi::companions::follow_subagent(&client, &chat_id, &doc_id, frozen, sink);
        let attached = follow.is_some();
        *self.subagent.lock().unwrap() = follow;
        attached
    }

    pub fn set_viewport(&self, width: f32, text_scale: f32) {
        self.send(Msg::Viewport {
            width,
            scale: text_scale,
        });
    }

    /// Render formulas (in `face`, at `size_percent` of the text around
    /// them, clamped to 75–200), or show them as their TeX source.
    pub fn set_math(&self, enabled: bool, face: MathFace, size_percent: u16) {
        self.send(Msg::Math(MathSettings::new(enabled, face.into(), size_percent)));
    }

    /// How much of a turn's thinking and tool calls this transcript shows
    /// (Summary / In progress / Full / Expanded).
    pub fn set_density(&self, density: TranscriptDensity) {
        self.send(Msg::Density(density));
    }

    /// Expand/collapse a disclosure (tool group, long user message).
    pub fn toggle(&self, key: u64) {
        self.send(Msg::Toggle(key));
    }

    /// Flip one tool row's inline detail (`open` = its state as painted).
    pub fn toggle_detail(&self, row: u64, detail: u64, open: bool) {
        self.send(Msg::ToggleDetail { row, detail, open });
    }

    /// The latest published frame.
    pub fn frame(&self) -> Arc<LayoutFrame> {
        self.shared.frame.lock().unwrap().clone()
    }

    /// Feed markdown fixtures directly (demo screens, benchmarks, tests).
    pub fn set_debug_entries(&self, entries: Vec<DebugEntry>, working: bool) {
        self.send(Msg::Input(debug_input(entries, working)));
    }

    pub fn close(&self) {
        self.watch.lock().unwrap().take();
        self.followed.lock().unwrap().take();
        self.prompts.lock().unwrap().take();
        self.subagent.lock().unwrap().take();
        self.visuals.shutdown();
        self.prs.shutdown();
        self.send(Msg::Shutdown);
    }
}

impl TranscriptView {
    /// Feed a session snapshot (called by the client bridge in Rust).
    pub fn set_input(&self, input: TranscriptInput) {
        self.send(Msg::Input(input));
    }

    fn send(&self, msg: Msg) {
        let _ = self.tx.lock().unwrap().send(msg);
    }
}

impl Drop for TranscriptView {
    fn drop(&mut self) {
        self.visuals.shutdown();
        self.prs.shutdown();
        self.send(Msg::Shutdown);
    }
}

pub(crate) fn debug_input(entries: Vec<DebugEntry>, working: bool) -> TranscriptInput {
    TranscriptInput {
        entries: entries
            .into_iter()
            .map(|e| {
                Arc::new(SessionMessageEntry {
                    parts: vec![MessagePart::Text {
                        id: "t0".into(),
                        text: e.text,
                    }],
                    id: e.id,
                    role: if e.user { MessageRole::User } else { MessageRole::Assistant },
                    created_at: 0,
                    device_id: String::new(),
                    status: Some(if e.streaming { MessageStatus::Streaming } else { MessageStatus::Complete }),
                    continuation_of: None,
                    duration_ms: None,
                })
            })
            .collect(),
        pending: Vec::new(),
        working,
        working_since_ms: None,
        streaming: working,
        workspace: None,
    }
}

struct HeightMemo {
    core: Arc<RowCore>,
    gap: Gap,
    width: f32,
    height: f32,
}

pub(crate) struct Worker {
    typo: Typography,
    cache: WidthCache,
    builder: RowBuilder,
    heights: HashMap<u64, HeightMemo>,
    input: TranscriptInput,
    width: f32,
    math: MathSettings,
    /// Formulas zatex rejected (bounded; see `MathFailures`).
    math_failures: MathFailures,
    revision: u64,
    shared: Arc<Shared>,
    listener: Option<Arc<dyn LayoutListener>>,
    visuals: Option<Arc<crate::visual::VisualHub>>,
    /// Looks up the pull requests prepared links name.
    prs: Option<Arc<pr_marks::PrWatcher>>,
}

impl Worker {
    fn new(
        text: &TextSystem,
        shared: Arc<Shared>,
        listener: Arc<dyn LayoutListener>,
        visuals: Option<Arc<crate::visual::VisualHub>>,
    ) -> Self {
        Self {
            typo: typography(text),
            cache: WidthCache::new(),
            builder: RowBuilder::default(),
            heights: HashMap::new(),
            input: TranscriptInput::default(),
            width: 0.0,
            math: MathSettings::default(),
            math_failures: MathFailures::default(),
            revision: 0,
            shared,
            listener: Some(listener),
            visuals,
            prs: None,
        }
    }

    fn run(mut self, rx: Receiver<Msg>) {
        while let Ok(first) = rx.recv() {
            // Coalesce everything queued: only the latest input matters.
            let mut dirty = false;
            for msg in std::iter::once(first).chain(rx.try_iter()) {
                match msg {
                    Msg::Shutdown => return,
                    Msg::Input(input) => {
                        self.input = input;
                        dirty = true;
                    }
                    Msg::Viewport { width, scale } => {
                        if (scale - self.typo.scale).abs() > f32::EPSILON {
                            self.typo.scale = scale;
                            // New sizes: every prepared paragraph is stale.
                            self.rebuild();
                            self.cache = WidthCache::new();
                        }
                        self.width = width;
                        dirty = true;
                    }
                    Msg::Math(math) => dirty |= self.set_math(math),
                    Msg::Density(density) => dirty |= self.set_density(density),
                    Msg::ToggleDetail { row, detail, open } => {
                        self.builder.detail_open.insert(detail, !open);
                        self.builder.invalidate(row);
                        dirty = true;
                    }
                    Msg::PrState(pr) => {
                        // Marks are part of prepared text: re-prepare only
                        // the blocks that reference this PR.
                        dirty |= self.builder.invalidate_pr(&pr);
                    }
                    Msg::Prompts(inbox) => {
                        // Entries with an ask card notice through their sigs.
                        self.builder.prompts = Some(inbox);
                        dirty = true;
                    }
                    Msg::Visual(key) => {
                        // Its row measures again from the visual's height.
                        if let Some(key) = key {
                            self.heights.remove(&key);
                        }
                        dirty = true;
                    }
                    Msg::Toggle(key) => {
                        if !self.builder.expanded.remove(&key) && !self.builder.collapsed.remove(&key) {
                            // First toggle flips the row's default.
                            if self.is_open(key) {
                                self.builder.collapsed.insert(key);
                            } else {
                                self.builder.expanded.insert(key);
                            }
                        }
                        self.builder.invalidate(key);
                        dirty = true;
                    }
                }
            }
            if dirty && self.width > 0.0 && self.typo.has_faces() {
                self.pass();
                // The width cache never evicts, and a streaming block that
                // falls back to the platform (CJK, emoji) or can't break (a
                // long hash) adds a whole-prefix entry per update. Past the
                // budget, start over: re-measuring is cheap next to the growth.
                if self.cache.stats().bytes > WIDTH_CACHE_BUDGET {
                    self.cache = WidthCache::new();
                }
            }
        }
    }

    /// Lay formulas out per `math` from now on; true if that changed.
    fn set_math(&mut self, math: MathSettings) -> bool {
        if math == self.math {
            return false;
        }
        self.math = math;
        // Formulas lay out anew (or as source); widths of the text around
        // them still hold, so the width cache stays.
        self.rebuild();
        true
    }

    /// Change transcript density; clears manual per-group/per-detail overrides
    /// and rebuilds rows so the new level takes immediate effect. No-op when
    /// unchanged.
    pub(crate) fn set_density(&mut self, density: TranscriptDensity) -> bool {
        if density == self.builder.density {
            return false;
        }
        self.builder.density = density;
        self.builder.expanded.clear();
        self.builder.collapsed.clear();
        self.builder.detail_open.clear();
        self.rebuild();
        true
    }

    /// Drop every prepared row so the next pass rebuilds them all (with new
    /// versions) — but what the user opened or folded stays so.
    fn rebuild(&mut self) {
        let old = std::mem::take(&mut self.builder);
        self.builder.density = old.density;
        self.builder.expanded = old.expanded;
        self.builder.collapsed = old.collapsed;
        self.builder.detail_open = old.detail_open;
        self.builder.visual_slots = old.visual_slots;
        self.builder.prompts = old.prompts;
        self.heights.clear();
    }

    fn is_open(&self, key: u64) -> bool {
        let frame = self.shared.frame.lock().unwrap().clone();
        frame
            .index_of(key)
            .and_then(|i| frame.rows.get(i as usize))
            .is_some_and(|r| match &r.core.content {
                rows::Content::Tools(t) => t.expanded,
                rows::Content::User(u) => u.expanded,
                _ => false,
            })
    }

    pub(crate) fn pass(&mut self) -> Arc<LayoutFrame> {
        let started = Instant::now();
        let mut prs = Vec::new();
        let placed: Vec<Placed> = {
            let mut ctx = Ctx {
                typo: &mut self.typo,
                cache: &mut self.cache,
                math: self.math,
                math_failures: &mut self.math_failures,
                in_table: false,
                math_area: 0.0,
                prs: Some(&mut prs),
            };
            self.builder.build(&mut ctx, &self.input)
        };
        if let Some(watcher) = &self.prs {
            watcher.observe(prs);
        }
        let px = Px(self.typo.scale);
        let mut rows = Vec::with_capacity(placed.len());
        let mut y = 0.0f32;
        let mut live = HashMap::with_capacity(placed.len());
        for p in placed {
            let (epoch, visual) = match &p.core.content {
                rows::Content::Visual(slot) => {
                    if let Some(visuals) = &self.visuals {
                        visuals.ensure(slot, p.core.key, rows::column_width(px, self.width), self.typo.scale);
                    }
                    slot.snapshot()
                }
                _ => (0, None),
            };
            let height = match self.heights.remove(&p.core.key) {
                Some(m)
                    if Arc::ptr_eq(&m.core, &p.core) && m.gap == p.gap && m.width == self.width && visual.is_none() =>
                {
                    m.height
                }
                _ => place_row(&p.core, p.gap, px, self.width, visual, None),
            };
            live.insert(
                p.core.key,
                HeightMemo {
                    core: p.core.clone(),
                    gap: p.gap,
                    width: self.width,
                    height,
                },
            );
            rows.push(FrameRow {
                core: p.core,
                gap: p.gap,
                y,
                height,
                epoch,
                visual,
            });
            y += height;
        }
        self.heights = live;
        let fork_states: HashMap<Arc<str>, RowForkState> = self
            .input
            .entries
            .iter()
            .filter(|e| !e.id.is_empty() && e.role == MessageRole::Assistant)
            .filter_map(|e| {
                let state = match e.status {
                    Some(MessageStatus::Complete) => RowForkState::Available {
                        entry_id: e.id.clone(),
                    },
                    Some(MessageStatus::Streaming) => RowForkState::Streaming,
                    _ => return None,
                };
                Some((Arc::from(e.id.as_str()), state))
            })
            .collect();
        // Bottom breathing room below the last row.
        let total = y + px.v(16.0);
        let unchanged = {
            let prev = self.shared.frame.lock().unwrap();
            self.revision > 0
                && prev.width == self.width
                && prev.scale == self.typo.scale
                && prev.total == total
                && prev.styles.len() == self.typo.table().len()
                && prev.fork_states == fork_states
                && prev.rows.len() == rows.len()
                && prev.rows.iter().zip(&rows).all(|(a, b)| {
                    Arc::ptr_eq(&a.core, &b.core)
                        && a.gap == b.gap
                        && a.epoch == b.epoch
                        && a.visual == b.visual
                        && a.y == b.y
                        && a.height == b.height
                })
        };
        if unchanged {
            return self.shared.frame.lock().unwrap().clone();
        }
        self.revision += 1;
        let frame = Arc::new(LayoutFrame {
            revision: self.revision,
            width: self.width,
            scale: self.typo.scale,
            rows,
            total,
            styles: Arc::new(self.typo.table().to_vec()),
            index: OnceLock::new(),
            fork_states,
            build_micros: started.elapsed().as_micros() as u64,
        });
        *self.shared.frame.lock().unwrap() = frame.clone();
        if let Some(l) = &self.listener {
            l.frame_ready(self.revision);
        }
        frame
    }
}

#[cfg(test)]
pub(crate) mod tests;
