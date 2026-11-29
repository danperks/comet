//! Screen preview / share: DeviceRoom signaling + P2P media.
//!
//! The edge only sees ListDisplays / Start / Stop / SDP / ICE. Encoded video
//! is P2P: QUIC datagrams under TLS by default (STUN on the QUIC socket for
//! its public mapping), with the plaintext TCP socket kept as a
//! private-network-only fallback. When the viewer cannot dial the host at all
//! (cellular CGNAT, symmetric NAT, inbound UDP blocked), media rides the
//! edge's authenticated relay room instead ([`relay`]); there is no hole
//! punching.
//!
//! Nothing captures or injects input until the user at the host turns on
//! [`ScreenShareSettings::allow_remote`] (`{data_dir}/screen-share.json`,
//! device-local, off by default). `EngineRpc::handle` routes every method
//! [`handles`] claims here, after its relay-forwarding check consults
//! [`forwardable`].

mod host;
mod media;
mod quic;
mod relay;
mod stun;
mod view;

pub use host::ScreenHub;
pub use relay::RelayConfig;
pub use view::{
    InputSender, LinkStats, ScreenFrame, ScreenViews, ViewSession, ViewStatus, ViewerPressure,
};

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use async_trait::async_trait;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use futures::stream::{self, BoxStream, StreamExt};
use serde::Deserialize;
use zeron_capture::CaptureError;
use zeron_proto::screen::{
    FocusScreenAppParams, FocusScreenAppResult, IceCandidate, ListDisplaysResult,
    ListScreenAppsParams, ListScreenAppsResult, ResizeScreenDisplay, SHARING_OFF_ERROR,
    ScreenAnswer, ScreenCapability, ScreenIce, ScreenInput, ScreenInputBatch, ScreenOffer,
    ScreenPointerButton, ScreenRole, ScreenShareSettings, ScreenSnapshot, ScreenStart,
    ScreenViewFeedback, ScreenViewport, ScreenVirtualDisplay, SessionDescription, methods,
};
use zeron_rpc::{RpcError, RpcReply, RpcService, parse_params};

use crate::EngineRpc;

const SETTINGS_FILE: &str = "screen-share.json";

/// This device's host opt-in, persisted beside the other device-local
/// stores. Cheap to clone (shared inner).
#[derive(Clone)]
pub struct ScreenShareStore {
    path: Option<PathBuf>,
    allowed: Arc<AtomicBool>,
    write: Arc<Mutex<()>>,
}

impl ScreenShareStore {
    /// Load `{data_dir}/screen-share.json`; missing or corrupt is "off".
    pub fn load(data_dir: &Path) -> Self {
        let path = data_dir.join(SETTINGS_FILE);
        let settings: ScreenShareSettings = std::fs::read_to_string(&path)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default();
        Self {
            path: Some(path),
            allowed: Arc::new(AtomicBool::new(settings.allow_remote)),
            write: Arc::default(),
        }
    }

    /// A store that never touches disk, starting at `settings`.
    pub fn in_memory(settings: ScreenShareSettings) -> Self {
        Self {
            path: None,
            allowed: Arc::new(AtomicBool::new(settings.allow_remote)),
            write: Arc::default(),
        }
    }

    pub fn settings(&self) -> ScreenShareSettings {
        ScreenShareSettings {
            allow_remote: self.allowed.load(Ordering::Acquire),
        }
    }

    /// Persist (temp + rename), then publish. A failed write leaves the old
    /// value in force.
    pub fn set(&self, settings: ScreenShareSettings) -> Result<ScreenShareSettings, String> {
        let _guard = self.write.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(path) = &self.path {
            let json = serde_json::to_string_pretty(&settings).map_err(|e| e.to_string())?;
            let tmp = path.with_extension("json.tmp");
            std::fs::write(&tmp, json).map_err(|e| format!("write {}: {e}", tmp.display()))?;
            std::fs::rename(&tmp, path).map_err(|e| format!("rename {}: {e}", path.display()))?;
        }
        self.allowed.store(settings.allow_remote, Ordering::Release);
        Ok(settings)
    }

    fn flag(&self) -> Arc<AtomicBool> {
        self.allowed.clone()
    }
}

/// Shared across every `EngineRpc` built from one [`crate::EngineCore`].
#[derive(Clone)]
pub struct ScreenService {
    pub hub: ScreenHub,
    pub views: ScreenViews,
    pub settings: ScreenShareStore,
    relay: relay::RelaySlot,
}

impl ScreenService {
    /// The engine core's service, with the opt-in read from `data_dir`.
    #[must_use]
    pub fn load(data_dir: &Path) -> Arc<Self> {
        Arc::new(Self::with_store(ScreenShareStore::load(data_dir)))
    }

    #[must_use]
    pub fn with_store(settings: ScreenShareStore) -> Self {
        let relay = relay::RelaySlot::default();
        Self {
            hub: ScreenHub::gated_relayed(settings.flag(), relay.clone()),
            views: ScreenViews::with_relay(relay.clone()),
            settings,
            relay,
        }
    }

    /// The edge this engine signs in to: shares started from now on also
    /// wait in a relay room there, and views fall back to one. `None` (no
    /// edge) keeps screen sharing direct-only.
    pub fn set_relay(&self, relay: Option<RelayConfig>) {
        *self.relay.lock().unwrap_or_else(PoisonError::into_inner) = relay;
    }

    /// Whether this device currently lets its screen be captured or driven.
    pub fn sharing_allowed(&self) -> bool {
        self.settings.settings().allow_remote
    }

    /// Save the opt-in. Turning it off ends every capture session at once.
    pub async fn set_settings(
        &self,
        settings: ScreenShareSettings,
    ) -> Result<ScreenShareSettings, String> {
        let saved = self.settings.set(settings)?;
        if !saved.allow_remote {
            self.hub.stop_all().await;
        }
        Ok(saved)
    }

    pub async fn capability(&self) -> ScreenCapability {
        self.hub.capability().await
    }

    pub async fn list_displays(&self) -> Result<ListDisplaysResult, CaptureError> {
        self.hub.list_displays().await
    }

    /// See [`ScreenHub::start`].
    pub async fn start(
        &self,
        role: ScreenRole,
        display_id: Option<u32>,
        viewport: Option<ScreenViewport>,
        fit_physical: bool,
    ) -> Result<ScreenStart, CaptureError> {
        self.hub
            .start(role, display_id, viewport, fit_physical)
            .await
    }

    /// See [`ScreenHub::resize_display`].
    pub async fn resize_display(
        &self,
        resize: ResizeScreenDisplay,
    ) -> Result<ScreenVirtualDisplay, CaptureError> {
        self.hub
            .resize_display(&resize.session_id, resize.viewport)
            .await
    }

    /// See [`ScreenHub::list_apps`].
    pub async fn list_apps(
        &self,
        session_id: Option<&str>,
    ) -> Result<ListScreenAppsResult, CaptureError> {
        self.hub.list_apps(session_id).await
    }

    /// See [`ScreenHub::focus_app`].
    pub async fn focus_app(
        &self,
        params: FocusScreenAppParams,
    ) -> Result<FocusScreenAppResult, CaptureError> {
        self.hub.focus_app(params).await
    }

    pub async fn stop(&self, role: ScreenRole, session_id: Option<&str>) {
        self.hub.stop(role, session_id).await;
    }

    /// One frame, then nothing. See [`ScreenHub::snapshot`].
    pub async fn snapshot(&self, display_id: Option<u32>) -> Result<ScreenSnapshot, CaptureError> {
        self.hub.snapshot(display_id).await
    }

    pub async fn offer(&self, offer: ScreenOffer) -> Result<ScreenStart, CaptureError> {
        // Host is the TCP listener / offerer. A remote offer is recorded only
        // so ICE structs round-trip; Start remains the capture seam.
        let _ = self
            .hub
            .apply_answer(&offer.session_id, &offer.offer.sdp)
            .await;
        Ok(ScreenStart {
            session_id: offer.session_id,
            role: offer.role,
            offer: offer.offer,
            virtual_display: None,
            fitted_mirror: false,
        })
    }

    pub async fn answer(&self, answer: ScreenAnswer) -> Result<SessionDescription, CaptureError> {
        if !self
            .hub
            .apply_answer(&answer.session_id, &answer.answer.sdp)
            .await
        {
            return Err(CaptureError::Capture("unknown screen session".into()));
        }
        Ok(answer.answer)
    }

    pub async fn ice(&self, ice: ScreenIce) -> Result<IceCandidate, CaptureError> {
        if !self.hub.apply_ice(&ice.session_id).await {
            return Err(CaptureError::Capture("unknown screen session".into()));
        }
        Ok(ice.candidate)
    }

    pub async fn connect_view(&self, sdp: &str) -> Result<ViewSession, String> {
        if let Some(endpoint) = zeron_proto::screen::parse_screen_sdp(sdp)
            && let Some((fans, config, frames, pixels)) = self
                .hub
                .attach_local(&endpoint.session_id, &endpoint.token)
                .await
        {
            tracing::info!(session = %endpoint.session_id, "screen view attached in-process");
            return Ok(self
                .views
                .adopt_fan(endpoint.session_id, fans, config, frames, pixels)
                .await);
        }
        tracing::info!("screen view dialing peer candidates");
        self.views.connect(sdp).await
    }

    pub async fn connect_view_existing(&self, session_id: &str) -> Result<ViewSession, String> {
        self.views.existing(session_id).await
    }

    pub async fn stop_view(&self, session_id: &str) {
        self.views.stop(session_id).await;
    }

    /// Engine teardown: no capture or viewer outlives the core.
    pub async fn shutdown(&self) {
        self.hub.stop_all().await;
        self.views.stop_all().await;
    }
}

impl Default for ScreenService {
    fn default() -> Self {
        Self::with_store(ScreenShareStore::in_memory(ScreenShareSettings::default()))
    }
}

impl EngineRpc {
    /// Share the engine core's screen service with this RPC surface.
    pub fn with_screen(mut self, screen: Arc<ScreenService>) -> Self {
        self.screen = Some(screen);
        self
    }

    pub fn screen(&self) -> Result<&Arc<ScreenService>, RpcError> {
        self.screen
            .as_ref()
            .ok_or_else(|| RpcError::Failed("screen share is not available on this engine".into()))
    }
}

pub fn handles(method: &str) -> bool {
    matches!(
        method,
        methods::GET_SCREEN_CAPABILITY
            | methods::LIST_DISPLAYS
            | methods::START_SCREEN_SHARE
            | methods::STOP_SCREEN_SHARE
            | methods::RESIZE_SCREEN_DISPLAY
            | methods::LIST_SCREEN_APPS
            | methods::FOCUS_SCREEN_APP
            | methods::START_SCREEN_PREVIEW
            | methods::STOP_SCREEN_PREVIEW
            | methods::CAPTURE_SCREEN_FRAME
            | methods::SCREEN_OFFER
            | methods::SCREEN_ANSWER
            | methods::SCREEN_ICE
            | methods::CONNECT_SCREEN
            | methods::WATCH_SCREEN
            | methods::DISCONNECT_SCREEN
            | methods::SEND_SCREEN_INPUT
            | methods::SCREEN_VIEW_FEEDBACK
            | methods::GET_SCREEN_SHARE_SETTINGS
            | methods::SET_SCREEN_SHARE_SETTINGS
    )
}

/// Signalling and stills reach the host over its relay. The viewer calls
/// (connect/watch/disconnect) run where the viewer is, and the opt-in is
/// only ever read or written by the device it belongs to.
pub fn forwardable(method: &str) -> bool {
    matches!(
        method,
        methods::GET_SCREEN_CAPABILITY
            | methods::LIST_DISPLAYS
            | methods::START_SCREEN_SHARE
            | methods::STOP_SCREEN_SHARE
            | methods::RESIZE_SCREEN_DISPLAY
            | methods::LIST_SCREEN_APPS
            | methods::FOCUS_SCREEN_APP
            | methods::START_SCREEN_PREVIEW
            | methods::STOP_SCREEN_PREVIEW
            | methods::CAPTURE_SCREEN_FRAME
            | methods::SCREEN_OFFER
            | methods::SCREEN_ANSWER
            | methods::SCREEN_ICE
    )
}

/// Methods refused while the opt-in is off: everything that captures or makes
/// a display, and the capability/display probes, which can raise the Screen
/// Recording prompt on the host and describe its displays.
fn needs_opt_in(method: &str) -> bool {
    matches!(
        method,
        methods::GET_SCREEN_CAPABILITY
            | methods::LIST_DISPLAYS
            | methods::START_SCREEN_SHARE
            | methods::RESIZE_SCREEN_DISPLAY
            | methods::LIST_SCREEN_APPS
            | methods::FOCUS_SCREEN_APP
            | methods::START_SCREEN_PREVIEW
            | methods::CAPTURE_SCREEN_FRAME
    )
}

/// Wrap the service the host relay serves so the relay can never change the
/// opt-in: a peer on the account could otherwise turn sharing on remotely
/// and then start it. Nor can it drive a view this engine holds: input for a
/// view comes only from the client at this machine that opened it.
pub fn guard_relay(service: Arc<dyn RpcService>) -> Arc<dyn RpcService> {
    Arc::new(RelayGuard(service))
}

struct RelayGuard(Arc<dyn RpcService>);

#[async_trait]
impl RpcService for RelayGuard {
    async fn handle(&self, method: &str, params: serde_json::Value) -> Result<RpcReply, RpcError> {
        if method == methods::SET_SCREEN_SHARE_SETTINGS {
            return Err(RpcError::Failed(
                "screen sharing can only be changed on the device itself".into(),
            ));
        }
        if matches!(
            method,
            methods::SEND_SCREEN_INPUT | methods::SCREEN_VIEW_FEEDBACK
        ) {
            return Err(RpcError::Failed(
                "a screen view is driven only from the device that opened it".into(),
            ));
        }
        self.0.handle(method, params).await
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DisplayParams {
    #[serde(default)]
    display_id: Option<u32>,
    /// `StartScreenShare` only: share a display made to fit this view.
    #[serde(default)]
    viewport: Option<ScreenViewport>,
    /// With `viewport`: the monitor `display_id` names (else the main one)
    /// mirrors that display while the share runs.
    #[serde(default)]
    fit_physical: bool,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StopParams {
    #[serde(default)]
    session_id: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ViewParams {
    session_id: String,
}

#[derive(Debug, Deserialize)]
struct ConnectParams {
    #[serde(default)]
    sdp: Option<String>,
    #[serde(default)]
    offer: Option<SessionDescription>,
}

pub async fn handle_rpc(
    svc: &ScreenService,
    method: &str,
    params: serde_json::Value,
) -> Result<RpcReply, RpcError> {
    if needs_opt_in(method) && !svc.sharing_allowed() {
        return Err(RpcError::Failed(SHARING_OFF_ERROR.into()));
    }
    match method {
        methods::GET_SCREEN_CAPABILITY => RpcReply::value(&svc.capability().await),
        methods::LIST_DISPLAYS => {
            let listed = svc.list_displays().await.map_err(capture_rpc_error)?;
            RpcReply::value(&listed)
        }
        methods::START_SCREEN_SHARE | methods::START_SCREEN_PREVIEW => {
            let role = if method == methods::START_SCREEN_SHARE {
                ScreenRole::Share
            } else {
                ScreenRole::Preview
            };
            let p: DisplayParams = parse_lenient(params)?;
            let start = svc
                .start(role, p.display_id, p.viewport, p.fit_physical)
                .await
                .map_err(capture_rpc_error)?;
            RpcReply::value(&start)
        }
        methods::RESIZE_SCREEN_DISPLAY => {
            let resize: ResizeScreenDisplay = parse_params(params)?;
            let display = svc
                .resize_display(resize)
                .await
                .map_err(capture_rpc_error)?;
            RpcReply::value(&display)
        }
        methods::LIST_SCREEN_APPS => {
            let p: ListScreenAppsParams = parse_lenient(params)?;
            let listed = svc
                .list_apps(p.session_id.as_deref())
                .await
                .map_err(capture_rpc_error)?;
            RpcReply::value(&listed)
        }
        methods::FOCUS_SCREEN_APP => {
            let p: FocusScreenAppParams = parse_params(params)?;
            let focused = svc.focus_app(p).await.map_err(capture_rpc_error)?;
            RpcReply::value(&focused)
        }
        methods::STOP_SCREEN_SHARE | methods::STOP_SCREEN_PREVIEW => {
            let role = if method == methods::STOP_SCREEN_SHARE {
                ScreenRole::Share
            } else {
                ScreenRole::Preview
            };
            let p: StopParams = parse_lenient(params)?;
            svc.stop(role, p.session_id.as_deref()).await;
            RpcReply::value(&serde_json::json!({ "ok": true }))
        }
        methods::CAPTURE_SCREEN_FRAME => {
            let p: DisplayParams = parse_lenient(params)?;
            let shot = svc
                .snapshot(p.display_id)
                .await
                .map_err(capture_rpc_error)?;
            RpcReply::value(&shot)
        }
        methods::SCREEN_OFFER => {
            let offer: ScreenOffer = parse_params(params)?;
            let start = svc.offer(offer).await.map_err(capture_rpc_error)?;
            RpcReply::value(&start)
        }
        methods::SCREEN_ANSWER => {
            let answer: ScreenAnswer = parse_params(params)?;
            let desc = svc.answer(answer).await.map_err(capture_rpc_error)?;
            RpcReply::value(&desc)
        }
        methods::SCREEN_ICE => {
            let ice: ScreenIce = parse_params(params)?;
            let candidate = svc.ice(ice).await.map_err(capture_rpc_error)?;
            RpcReply::value(&candidate)
        }
        methods::CONNECT_SCREEN => {
            let p: ConnectParams = parse_params(params)?;
            let sdp = p
                .offer
                .map(|o| o.sdp)
                .or(p.sdp)
                .ok_or_else(|| RpcError::BadParams("ConnectScreen needs `sdp`".into()))?;
            let view = svc.connect_view(&sdp).await.map_err(RpcError::Failed)?;
            RpcReply::value(&serde_json::json!({ "sessionId": view.session_id }))
        }
        methods::WATCH_SCREEN => {
            let p: ViewParams = parse_params(params)?;
            let view = svc
                .connect_view_existing(&p.session_id)
                .await
                .map_err(RpcError::Failed)?;
            Ok(RpcReply::Stream(view_item_stream(view)))
        }
        methods::DISCONNECT_SCREEN => {
            let p: ViewParams = parse_params(params)?;
            svc.stop_view(&p.session_id).await;
            RpcReply::value(&serde_json::json!({ "ok": true }))
        }
        methods::SEND_SCREEN_INPUT => {
            let p: ScreenInputBatch = parse_params(params)?;
            let view = svc
                .connect_view_existing(&p.session_id)
                .await
                .map_err(RpcError::Failed)?;
            // Only QUIC and relay views carry input; the rest are watch-only, and
            // say so rather than swallowing what was asked.
            let delivered = view.input.is_live();
            if delivered {
                for event in p.events {
                    view.input.send(wire_input(event));
                }
            }
            RpcReply::value(&serde_json::json!({ "delivered": delivered }))
        }
        methods::SCREEN_VIEW_FEEDBACK => {
            let p: ScreenViewFeedback = parse_params(params)?;
            let view = svc
                .connect_view_existing(&p.session_id)
                .await
                .map_err(RpcError::Failed)?;
            if p.keyframe {
                view.pressure.request_keyframe();
            }
            for _ in 0..p.decode_dropped.min(FEEDBACK_DROPS_MAX) {
                view.pressure.record_decode_drop();
            }
            for _ in 0..p.render_dropped.min(FEEDBACK_DROPS_MAX) {
                view.pressure.record_render_drop();
            }
            if let Some(micros) = p.decode_latency_micros {
                view.pressure
                    .observe_decode_latency(std::time::Duration::from_micros(u64::from(micros)));
            }
            RpcReply::value(&serde_json::json!({ "ok": true }))
        }
        methods::GET_SCREEN_SHARE_SETTINGS => RpcReply::value(&svc.settings.settings()),
        methods::SET_SCREEN_SHARE_SETTINGS => {
            let p: ScreenShareSettings = parse_params(params)?;
            let saved = svc.set_settings(p).await.map_err(RpcError::Failed)?;
            RpcReply::value(&saved)
        }
        other => Err(RpcError::UnknownMethod(other.to_string())),
    }
}

/// Params where every field is optional; `null` (a bare call) is `{}`.
fn parse_lenient<T: serde::de::DeserializeOwned + Default>(
    params: serde_json::Value,
) -> Result<T, RpcError> {
    if params.is_null() {
        return Ok(T::default());
    }
    parse_params(params)
}

/// The most drops one `ScreenViewFeedback` counts: a second of video at any
/// rate a host sends, so a client's number never spins the engine.
const FEEDBACK_DROPS_MAX: u32 = 240;

/// A `SendScreenInput` event as the screen wire carries it.
fn wire_input(event: ScreenInput) -> zeron_screen_wire::InputEvent {
    use zeron_screen_wire::{InputEvent, PointerButton};
    match event {
        ScreenInput::PointerMove { x, y } => InputEvent::PointerMove { x, y },
        ScreenInput::PointerButton {
            button,
            pressed,
            x,
            y,
        } => InputEvent::PointerButton {
            button: match button {
                ScreenPointerButton::Left => PointerButton::Left,
                ScreenPointerButton::Right => PointerButton::Right,
                ScreenPointerButton::Middle => PointerButton::Middle,
            },
            pressed,
            x,
            y,
        },
        ScreenInput::Scroll { dx, dy, x, y } => InputEvent::Scroll { dx, dy, x, y },
        ScreenInput::Key {
            keycode,
            pressed,
            modifiers,
        } => InputEvent::Key {
            keycode,
            pressed,
            modifiers,
        },
    }
}

pub fn capture_rpc_error(err: CaptureError) -> RpcError {
    RpcError::Failed(err.to_string())
}

pub fn view_item_stream(mut view: ViewSession) -> BoxStream<'static, serde_json::Value> {
    let session_id = view.session_id.clone();
    let initial = view_json(&view, &view.status.borrow().clone());
    let (tx, rx) = tokio::sync::mpsc::channel(8);
    tokio::spawn(async move {
        loop {
            tokio::select! {
                changed = view.status.changed() => {
                    if changed.is_err() {
                        break;
                    }
                    let status = view.status.borrow().clone();
                    let payload = view_json(&view, &status);
                    if tx.send(payload).await.is_err() {
                        break;
                    }
                    if matches!(status, ViewStatus::Failed(_) | ViewStatus::Stopped) {
                        break;
                    }
                }
                changed = view.frames.changed() => {
                    if changed.is_err() {
                        break;
                    }
                    let status = view.status.borrow().clone();
                    let payload = view_json(&view, &status);
                    if tx.send(payload).await.is_err() {
                        break;
                    }
                }
            }
        }
        tracing::debug!(session = %session_id, "screen view watch ended");
    });
    stream::once(async move { initial })
        .chain(stream::unfold(rx, |mut rx| async move {
            rx.recv().await.map(|item| (item, rx))
        }))
        .boxed()
}

/// One `WatchScreen` item: the view's status and its latest frame, with what
/// a client that decodes and drives the view itself needs beside them: the
/// frame's id (a gap means frames were skipped, so wait for a keyframe),
/// whether the view carries input (`SendScreenInput`), and the link's last
/// measured second.
fn view_json(view: &ViewSession, status: &ViewStatus) -> serde_json::Value {
    let (status_s, error) = match status {
        ViewStatus::Connecting => ("connecting", None),
        ViewStatus::Live => ("live", None),
        ViewStatus::Failed(err) => ("failed", Some(err.as_str())),
        ViewStatus::Stopped => ("stopped", None),
    };
    let frame = view.frames.borrow();
    let frame = frame.as_ref();
    serde_json::json!({
        "sessionId": view.session_id,
        "status": status_s,
        "error": error,
        "codec": frame.and_then(|f| f.config.as_ref().map(|c| media::codec_name(c.codec))),
        "width": frame.and_then(|f| f.config.as_ref().map(|c| c.width)),
        "height": frame.and_then(|f| f.config.as_ref().map(|c| c.height)),
        "frameId": frame.map(|f| f.frame.frame_id),
        "keyframe": frame.map(|f| f.frame.keyframe),
        "ptsMicros": frame.map(|f| f.frame.pts_micros),
        "data": frame.map(|f| BASE64.encode(&f.frame.data)),
        "parameterSets": frame.and_then(|f| f.config.as_ref().map(|c| {
            c.parameter_sets.iter().map(|set| BASE64.encode(set)).collect::<Vec<_>>()
        })),
        "input": view.input.is_live(),
        "link": view.pressure.link().map(|link| serde_json::json!({
            "rttMicros": link.rtt_micros,
            "framesComplete": link.frames_complete,
            "framesDropped": link.frames_dropped,
        })),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: [&str; 20] = [
        methods::GET_SCREEN_CAPABILITY,
        methods::LIST_DISPLAYS,
        methods::START_SCREEN_SHARE,
        methods::STOP_SCREEN_SHARE,
        methods::RESIZE_SCREEN_DISPLAY,
        methods::LIST_SCREEN_APPS,
        methods::FOCUS_SCREEN_APP,
        methods::START_SCREEN_PREVIEW,
        methods::STOP_SCREEN_PREVIEW,
        methods::CAPTURE_SCREEN_FRAME,
        methods::SCREEN_OFFER,
        methods::SCREEN_ANSWER,
        methods::SCREEN_ICE,
        methods::CONNECT_SCREEN,
        methods::WATCH_SCREEN,
        methods::DISCONNECT_SCREEN,
        methods::SEND_SCREEN_INPUT,
        methods::SCREEN_VIEW_FEEDBACK,
        methods::GET_SCREEN_SHARE_SETTINGS,
        methods::SET_SCREEN_SHARE_SETTINGS,
    ];

    #[test]
    fn forwardable_is_a_subset_of_handles() {
        for method in ALL {
            assert!(handles(method), "{method}");
            if forwardable(method) {
                assert!(handles(method), "{method}");
            }
        }
        assert!(!handles("ListRepos"));
    }

    #[test]
    fn viewer_calls_and_the_opt_in_stay_local() {
        for method in [
            methods::CONNECT_SCREEN,
            methods::WATCH_SCREEN,
            methods::DISCONNECT_SCREEN,
            methods::SEND_SCREEN_INPUT,
            methods::SCREEN_VIEW_FEEDBACK,
            methods::GET_SCREEN_SHARE_SETTINGS,
            methods::SET_SCREEN_SHARE_SETTINGS,
        ] {
            assert!(!forwardable(method), "{method}");
        }
        assert!(forwardable(methods::CAPTURE_SCREEN_FRAME));
        assert!(forwardable(methods::START_SCREEN_SHARE));
        assert!(forwardable(methods::RESIZE_SCREEN_DISPLAY));
        assert!(forwardable(methods::LIST_SCREEN_APPS));
        assert!(forwardable(methods::FOCUS_SCREEN_APP));
        assert!(forwardable(methods::SCREEN_ICE));
    }

    #[test]
    fn start_params_take_a_viewport_and_old_viewers_send_none() {
        let old: DisplayParams = parse_lenient(serde_json::json!({ "displayId": 3 })).unwrap();
        assert_eq!(old.display_id, Some(3));
        assert_eq!(old.viewport, None);

        let new: DisplayParams =
            parse_lenient(serde_json::json!({ "viewport": { "width": 402, "height": 781 } }))
                .unwrap();
        assert_eq!(new.display_id, None);
        assert_eq!(new.viewport, Some(ScreenViewport::new(402, 781)));
        assert!(!new.fit_physical);

        let fitted: DisplayParams = parse_lenient(serde_json::json!({
            "displayId": 3,
            "viewport": { "width": 402, "height": 781 },
            "fitPhysical": true,
        }))
        .unwrap();
        assert_eq!(fitted.display_id, Some(3));
        assert!(fitted.fit_physical);
    }

    #[tokio::test]
    async fn resizing_an_unknown_screen_share_fails() {
        let svc = ScreenService::with_store(ScreenShareStore::in_memory(ScreenShareSettings {
            allow_remote: true,
        }));
        let reply = handle_rpc(
            &svc,
            methods::RESIZE_SCREEN_DISPLAY,
            serde_json::json!({ "sessionId": "gone", "viewport": { "width": 402, "height": 781 } }),
        )
        .await;
        let Err(RpcError::Failed(err)) = reply else {
            panic!("a resize with no session must fail");
        };
        assert!(err.contains("unknown screen session"), "{err}");
    }

    #[tokio::test]
    async fn focusing_an_unknown_screen_share_fails() {
        let svc = ScreenService::with_store(ScreenShareStore::in_memory(ScreenShareSettings {
            allow_remote: true,
        }));
        let reply = handle_rpc(
            &svc,
            methods::FOCUS_SCREEN_APP,
            serde_json::json!({ "sessionId": "gone", "pid": 42 }),
        )
        .await;
        let Err(RpcError::Failed(err)) = reply else {
            panic!("focusing with no session must fail");
        };
        assert!(err.contains("unknown screen session"), "{err}");
    }

    #[test]
    fn settings_default_off_and_persist() {
        let dir = tempfile::tempdir().unwrap();
        let store = ScreenShareStore::load(dir.path());
        assert!(!store.settings().allow_remote);
        store
            .set(ScreenShareSettings { allow_remote: true })
            .unwrap();
        assert!(store.flag().load(Ordering::Acquire));
        assert!(ScreenShareStore::load(dir.path()).settings().allow_remote);
        assert!(!dir.path().join("screen-share.json.tmp").exists());

        std::fs::write(dir.path().join(SETTINGS_FILE), "{not json").unwrap();
        assert!(!ScreenShareStore::load(dir.path()).settings().allow_remote);
    }

    #[tokio::test]
    async fn capture_is_refused_while_the_opt_in_is_off() {
        let svc = ScreenService::default();
        for method in [
            methods::GET_SCREEN_CAPABILITY,
            methods::LIST_DISPLAYS,
            methods::START_SCREEN_SHARE,
            methods::RESIZE_SCREEN_DISPLAY,
            methods::LIST_SCREEN_APPS,
            methods::FOCUS_SCREEN_APP,
            methods::START_SCREEN_PREVIEW,
            methods::CAPTURE_SCREEN_FRAME,
        ] {
            let Err(RpcError::Failed(err)) = handle_rpc(&svc, method, serde_json::json!({})).await
            else {
                panic!("{method} must be refused");
            };
            assert_eq!(err, SHARING_OFF_ERROR);
        }
        // Stopping and reading the setting are always fine.
        assert!(
            handle_rpc(&svc, methods::STOP_SCREEN_SHARE, serde_json::Value::Null)
                .await
                .is_ok()
        );
        assert!(
            handle_rpc(
                &svc,
                methods::GET_SCREEN_SHARE_SETTINGS,
                serde_json::json!({})
            )
            .await
            .is_ok()
        );
    }

    #[tokio::test]
    async fn the_relay_cannot_change_the_opt_in() {
        let svc = Arc::new(ScreenService::default());
        struct Direct(Arc<ScreenService>);
        #[async_trait]
        impl RpcService for Direct {
            async fn handle(
                &self,
                method: &str,
                params: serde_json::Value,
            ) -> Result<RpcReply, RpcError> {
                handle_rpc(&self.0, method, params).await
            }
        }
        let relay = guard_relay(Arc::new(Direct(svc.clone())));
        let refused = relay
            .handle(
                methods::SET_SCREEN_SHARE_SETTINGS,
                serde_json::json!({ "allowRemote": true }),
            )
            .await;
        assert!(refused.is_err());
        assert!(!svc.sharing_allowed());
        assert!(
            relay
                .handle(methods::GET_SCREEN_SHARE_SETTINGS, serde_json::json!({}))
                .await
                .is_ok()
        );
    }
    #[tokio::test]
    async fn the_relay_cannot_drive_a_view() {
        let svc = Arc::new(ScreenService::default());
        struct Direct(Arc<ScreenService>);
        #[async_trait]
        impl RpcService for Direct {
            async fn handle(
                &self,
                method: &str,
                params: serde_json::Value,
            ) -> Result<RpcReply, RpcError> {
                handle_rpc(&self.0, method, params).await
            }
        }
        let relay = guard_relay(Arc::new(Direct(svc)));
        for method in [methods::SEND_SCREEN_INPUT, methods::SCREEN_VIEW_FEEDBACK] {
            let refused = relay
                .handle(
                    method,
                    serde_json::json!({ "sessionId": "view-1", "events": [] }),
                )
                .await;
            let Err(RpcError::Failed(why)) = refused else {
                panic!("{method} went through the relay");
            };
            assert!(why.contains("only from the device that opened it"), "{why}");
        }
    }

    /// `SendScreenInput`'s JSON is the screen wire's events, field for field,
    /// and its modifier bits are the wire's own.
    #[test]
    fn input_events_map_onto_the_screen_wire() {
        use zeron_proto::screen::input_modifiers as bits;
        use zeron_screen_wire::{InputEvent, PointerButton, modifiers as wire};
        assert_eq!(
            (bits::SHIFT, bits::CONTROL, bits::OPTION, bits::COMMAND),
            (wire::SHIFT, wire::CONTROL, wire::OPTION, wire::COMMAND)
        );
        assert_eq!(
            (bits::CAPS_LOCK, bits::FUNCTION),
            (wire::CAPS_LOCK, wire::FUNCTION)
        );
        let batch: ScreenInputBatch = serde_json::from_value(serde_json::json!({
            "sessionId": "view-1",
            "events": [
                { "type": "pointerMove", "x": 0.25, "y": 0.5 },
                { "type": "pointerButton", "button": "right", "pressed": true, "x": 0.25, "y": 0.5 },
                { "type": "scroll", "dx": 0.0, "dy": -2.0, "x": 0.5, "y": 0.5 },
                { "type": "key", "keycode": 0, "pressed": true, "modifiers": 9 },
            ],
        }))
        .unwrap();
        assert_eq!(batch.session_id, "view-1");
        let wired: Vec<InputEvent> = batch.events.into_iter().map(wire_input).collect();
        assert_eq!(
            wired,
            vec![
                InputEvent::PointerMove { x: 0.25, y: 0.5 },
                InputEvent::PointerButton {
                    button: PointerButton::Right,
                    pressed: true,
                    x: 0.25,
                    y: 0.5
                },
                InputEvent::Scroll {
                    dx: 0.0,
                    dy: -2.0,
                    x: 0.5,
                    y: 0.5
                },
                InputEvent::Key {
                    keycode: 0,
                    pressed: true,
                    modifiers: wire::SHIFT | wire::COMMAND
                },
            ]
        );
    }
}
