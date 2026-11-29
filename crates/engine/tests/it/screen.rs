//! Screen share over RPC: signalling types, the host opt-in, the viewer's
//! dial path, and typed capture errors.
//!
//! Capturing needs the Screen Recording grant, which a test binary on macOS
//! does not have (and asking for it pops a system dialog). Those tests are
//! ignored on macOS; the viewer path is covered against a fake host that
//! speaks the TCP fallback's wire format byte for byte, which also pins that
//! format for the iOS viewer.

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use zeron_capture::{CaptureConfig, CaptureError, preflight_screen_capture_permission};
use zeron_engine::{EngineCore, HarnessRegistry};
use zeron_proto::screen::{
    CandidateKind, IceCandidate, ListDisplaysResult, SHARING_OFF_ERROR, ScreenAnswer,
    ScreenCapability, ScreenIce, ScreenOffer, ScreenPermission, ScreenRole, ScreenShareSettings,
    SessionDescription, SocketCandidate, encode_screen_sdp, hide_screen_ui, methods,
    parse_screen_sdp,
};
use zeron_rpc::RpcClient;

fn assemble(dir: &std::path::Path) -> EngineCore {
    std::fs::create_dir_all(dir).expect("data dir");
    EngineCore::assemble(
        dir,
        Arc::new(HarnessRegistry::new()),
        zeron_proto::HarnessId::Mock,
        None,
    )
    .expect("engine assembles")
}

fn client(core: &EngineCore) -> RpcClient {
    zeron_rpc::memory_client(core.rpc_service())
}

async fn allow(client: &RpcClient) {
    let saved: ScreenShareSettings = client
        .call_as(
            methods::SET_SCREEN_SHARE_SETTINGS,
            json!({ "allowRemote": true }),
        )
        .await
        .expect("SetScreenShareSettings");
    assert!(saved.allow_remote);
}

#[test]
fn signaling_types_round_trip() {
    let offer = ScreenOffer {
        session_id: "sess".into(),
        role: ScreenRole::Share,
        offer: SessionDescription {
            typ: "offer".into(),
            sdp: encode_screen_sdp(
                "sess",
                "token",
                9,
                None,
                &[SocketCandidate {
                    ip: "10.0.0.2".into(),
                    port: 9,
                    kind: CandidateKind::Host,
                }],
            ),
        },
    };
    let json = serde_json::to_value(&offer).unwrap();
    let back: ScreenOffer = serde_json::from_value(json).unwrap();
    assert_eq!(back, offer);

    let answer = ScreenAnswer {
        session_id: "sess".into(),
        answer: SessionDescription {
            typ: "answer".into(),
            sdp: "v=0\r\n".into(),
        },
    };
    let json = serde_json::to_value(&answer).unwrap();
    assert_eq!(json["answer"]["type"], "answer");
    let back: ScreenAnswer = serde_json::from_value(json).unwrap();
    assert_eq!(back, answer);

    let ice = ScreenIce {
        session_id: "sess".into(),
        candidate: IceCandidate {
            candidate: "candidate:1 1 TCP 1 10.0.0.2 9 typ host".into(),
            sdp_mid: Some("0".into()),
            sdp_m_line_index: Some(0),
        },
    };
    let json = serde_json::to_value(&ice).unwrap();
    let back: ScreenIce = serde_json::from_value(json).unwrap();
    assert_eq!(back, ice);
    assert!(parse_screen_sdp(&offer.offer.sdp).is_some());
}

/// The SDP dialect is a wire contract with the iOS viewer.
#[test]
fn sdp_keeps_the_ios_dialect() {
    let sdp = encode_screen_sdp(
        "s1",
        "tok",
        49152,
        Some(&zeron_proto::screen::QuicOffer {
            port: 49153,
            cert_sha256_hex: "ab".repeat(32),
            srflx: None,
        }),
        &[SocketCandidate {
            ip: "192.168.1.20".into(),
            port: 49152,
            kind: CandidateKind::Host,
        }],
    );
    for line in [
        "s=comet-screen",
        "m=application 49152 TCP/COMET 0",
        "a=comet-quic:49153",
        "a=ice-ufrag:s1",
        "a=ice-pwd:tok",
    ] {
        assert!(sdp.contains(line), "missing {line:?} in {sdp}");
    }
}

#[test]
fn capture_errors_are_typed() {
    assert_eq!(
        CaptureConfig {
            width: 0,
            ..CaptureConfig::default()
        }
        .validate(),
        Err(CaptureError::InvalidConfiguration(
            "width and height must be non-zero".into()
        ))
    );
    #[cfg(not(target_os = "macos"))]
    {
        assert_eq!(
            preflight_screen_capture_permission(),
            Err(CaptureError::Unsupported)
        );
    }
    #[cfg(target_os = "macos")]
    {
        // Preflight never prompts; it only reports.
        assert!(preflight_screen_capture_permission().is_ok());
    }
}

/// Off by default: nothing that captures runs until the user at this device
/// opts in, and the choice survives a restart.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_host_opt_in_is_off_by_default_and_persists() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = tmp.path().join("data");
    let core = assemble(&dir);
    let rpc = client(&core);

    let settings: ScreenShareSettings = rpc
        .call_as(methods::GET_SCREEN_SHARE_SETTINGS, json!({}))
        .await
        .expect("GetScreenShareSettings");
    assert!(!settings.allow_remote);
    // Probing counts too: it can raise the host's Screen Recording prompt.
    for method in [
        methods::GET_SCREEN_CAPABILITY,
        methods::LIST_DISPLAYS,
        methods::LIST_SCREEN_APPS,
        methods::FOCUS_SCREEN_APP,
        methods::START_SCREEN_SHARE,
        methods::START_SCREEN_PREVIEW,
        methods::CAPTURE_SCREEN_FRAME,
    ] {
        let err = rpc
            .call(method, json!({ "displayId": 1 }))
            .await
            .expect_err("capture must be refused while sharing is off");
        assert!(
            err.to_string().contains(SHARING_OFF_ERROR),
            "{method}: {err}"
        );
    }
    // Stopping is always allowed (and a no-op with nothing running).
    rpc.call(methods::STOP_SCREEN_SHARE, json!({}))
        .await
        .expect("StopScreenShare");

    allow(&rpc).await;
    assert!(core.screen.sharing_allowed());
    let on_disk: Value = serde_json::from_str(
        &std::fs::read_to_string(dir.join("screen-share.json")).expect("settings file"),
    )
    .expect("settings json");
    assert_eq!(on_disk, json!({ "allowRemote": true }));

    core.shutdown().await;
    drop(rpc);
    drop(core);
    let core = assemble(&dir);
    assert!(
        core.screen.sharing_allowed(),
        "the opt-in survives a restart"
    );
    let off: ScreenShareSettings = client(&core)
        .call_as(
            methods::SET_SCREEN_SHARE_SETTINGS,
            json!({ "allowRemote": false }),
        )
        .await
        .expect("turn off");
    assert!(!off.allow_remote);
    assert!(!core.screen.sharing_allowed());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn screen_app_mode_rpcs_route_through_engine() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let core = assemble(&tmp.path().join("data"));
    let rpc = client(&core);
    allow(&rpc).await;

    #[cfg(target_os = "macos")]
    {
        let listed: zeron_proto::screen::ListScreenAppsResult = rpc
            .call_as(methods::LIST_SCREEN_APPS, json!({}))
            .await
            .expect("ListScreenApps");
        for app in &listed.apps {
            assert!(app.pid > 0);
            assert!(!app.name.is_empty());
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let err = rpc
            .call(methods::LIST_SCREEN_APPS, json!({}))
            .await
            .expect_err("unsupported off macOS");
        assert!(err.to_string().contains("unsupported"), "{err}");
    }

    let err = rpc
        .call(
            methods::FOCUS_SCREEN_APP,
            json!({ "sessionId": "no-such-session", "pid": 1 }),
        )
        .await
        .expect_err("unknown session must fail");
    assert!(err.to_string().contains("unknown screen session"), "{err}");

    core.shutdown().await;
}

/// A fake host speaking the TCP fallback: `COMETSCR` + u32 token length +
/// token, then `kind u8 | len u32 | body` messages.
async fn fake_tcp_host(token: &'static str) -> (u16, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = listener.local_addr().unwrap().port();
    let task = tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.expect("accept");
        let mut magic = [0u8; 8];
        sock.read_exact(&mut magic).await.expect("magic");
        assert_eq!(&magic, b"COMETSCR");
        let len = sock.read_u32().await.expect("token len") as usize;
        let mut presented = vec![0u8; len];
        sock.read_exact(&mut presented).await.expect("token");
        assert_eq!(presented, token.as_bytes());

        let config = serde_json::to_vec(&json!({
            "codec": "h264",
            "width": 1280,
            "height": 720,
            "fps": 30,
            "parameterSets": ["Z0I=", "aM4="],
        }))
        .unwrap();
        sock.write_u8(1).await.unwrap();
        sock.write_u32(config.len() as u32).await.unwrap();
        sock.write_all(&config).await.unwrap();

        let mut frame = Vec::new();
        frame.extend_from_slice(&7u64.to_be_bytes());
        frame.extend_from_slice(&33_000u64.to_be_bytes());
        frame.push(1);
        frame.extend_from_slice(&[0, 0, 0, 1, 0x65, 9]);
        sock.write_u8(2).await.unwrap();
        sock.write_u32(frame.len() as u32).await.unwrap();
        sock.write_all(&frame).await.unwrap();
        sock.flush().await.unwrap();
        // Hold the socket until the viewer disconnects.
        let mut sink = Vec::new();
        let _ = sock.read_to_end(&mut sink).await;
    });
    (port, task)
}

/// ConnectScreen → WatchScreen → DisconnectScreen against a host on
/// loopback, over the TCP fallback (no QUIC offered).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn viewer_dials_a_loopback_host_and_streams_frames() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let core = assemble(&tmp.path().join("data"));
    let rpc = client(&core);
    let (port, host) = fake_tcp_host("tok-secret").await;
    let sdp = encode_screen_sdp(
        "view-1",
        "tok-secret",
        port,
        None,
        &[SocketCandidate {
            ip: "127.0.0.1".into(),
            port,
            kind: CandidateKind::Host,
        }],
    );
    let connected = rpc
        .call(methods::CONNECT_SCREEN, json!({ "sdp": sdp }))
        .await
        .expect("ConnectScreen");
    assert_eq!(connected["sessionId"], "view-1");

    let mut items = rpc
        .subscribe(methods::WATCH_SCREEN, json!({ "sessionId": "view-1" }))
        .await
        .expect("WatchScreen");
    let frame = tokio::time::timeout(Duration::from_secs(5), async {
        while let Some(item) = items.recv().await {
            if item["status"] == "failed" {
                panic!("view failed: {item}");
            }
            if item["data"].is_string() {
                return item;
            }
        }
        panic!("watch ended without a frame");
    })
    .await
    .expect("a frame within 5s");
    assert_eq!(frame["status"], "live");
    assert_eq!(frame["codec"], "h264");
    assert_eq!(frame["width"], 1280);
    assert_eq!(frame["keyframe"], true);
    assert_eq!(frame["ptsMicros"], 33_000);
    assert_eq!(frame["data"], "AAAAAWUJ");
    assert_eq!(frame["parameterSets"], json!(["Z0I=", "aM4="]));
    // What a client that decodes and drives the view itself needs: the
    // frame's id, and that this view (the TCP fallback) is watch-only and
    // has measured no link.
    assert_eq!(frame["frameId"], 7);
    assert_eq!(frame["input"], false);
    assert!(frame["link"].is_null());
    let sent = rpc
        .call(
            methods::SEND_SCREEN_INPUT,
            json!({
                "sessionId": "view-1",
                "events": [{ "type": "pointerMove", "x": 0.5, "y": 0.5 }],
            }),
        )
        .await
        .expect("SendScreenInput");
    assert_eq!(sent["delivered"], false, "a TCP view carries no input");
    let heard = rpc
        .call(
            methods::SCREEN_VIEW_FEEDBACK,
            json!({ "sessionId": "view-1", "keyframe": true, "decodeDropped": 2 }),
        )
        .await
        .expect("ScreenViewFeedback");
    assert_eq!(heard["ok"], true);
    for method in [methods::SEND_SCREEN_INPUT, methods::SCREEN_VIEW_FEEDBACK] {
        let unknown = rpc
            .call(method, json!({ "sessionId": "nobody", "events": [] }))
            .await;
        assert!(unknown.is_err(), "{method} for a view that isn't open");
    }

    rpc.call(methods::DISCONNECT_SCREEN, json!({ "sessionId": "view-1" }))
        .await
        .expect("DisconnectScreen");
    tokio::time::timeout(Duration::from_secs(5), host)
        .await
        .expect("host sees the viewer leave")
        .expect("host task");
}

/// The unencrypted fallback never dials a public address.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn plaintext_fallback_refuses_public_candidates() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let core = assemble(&tmp.path().join("data"));
    let rpc = client(&core);
    let sdp = encode_screen_sdp(
        "view-2",
        "tok",
        40000,
        None,
        &[SocketCandidate {
            ip: "203.0.113.4".into(),
            port: 40000,
            kind: CandidateKind::Srflx,
        }],
    );
    rpc.call(methods::CONNECT_SCREEN, json!({ "sdp": sdp }))
        .await
        .expect("ConnectScreen");
    let mut items = rpc
        .subscribe(methods::WATCH_SCREEN, json!({ "sessionId": "view-2" }))
        .await
        .expect("WatchScreen");
    let failed = tokio::time::timeout(Duration::from_secs(5), async {
        while let Some(item) = items.recv().await {
            if item["status"] == "failed" {
                return item;
            }
        }
        panic!("watch ended without failing");
    })
    .await
    .expect("fails fast");
    assert!(
        failed["error"]
            .as_str()
            .is_some_and(|e| e.contains("private-network")),
        "{failed}"
    );
}

/// Page-open path: one frame, decodable on its own, and no session left behind.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[cfg_attr(target_os = "macos", ignore = "needs the Screen Recording grant")]
async fn capture_screen_frame_returns_one_still_without_a_session() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let core = assemble(&tmp.path().join("data"));
    let rpc = client(&core);
    allow(&rpc).await;

    let cap: ScreenCapability = rpc
        .call_as(methods::GET_SCREEN_CAPABILITY, json!({}))
        .await
        .expect("GetScreenCapability");

    if !cap.can_share {
        // No displays / no permission / not macOS: the still is refused, not faked.
        rpc.call(methods::CAPTURE_SCREEN_FRAME, json!({}))
            .await
            .expect_err("no capture host must not invent a frame");
        return;
    }

    let shot: zeron_proto::screen::ScreenSnapshot = rpc
        .call_as(methods::CAPTURE_SCREEN_FRAME, json!({}))
        .await
        .expect("CaptureScreenFrame");
    assert!(shot.keyframe, "a still must be decodable on its own");
    assert!(!shot.data.is_empty());
    assert!(
        shot.parameter_sets.len() >= 2,
        "SPS/PPS travel with the still"
    );
    assert!(shot.width > 0 && shot.height > 0);

    rpc.call(methods::STOP_SCREEN_PREVIEW, json!({}))
        .await
        .expect("StopScreenPreview is a no-op after a still");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[cfg_attr(target_os = "macos", ignore = "needs the Screen Recording grant")]
async fn list_displays_and_capability() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let core = assemble(&tmp.path().join("data"));
    let rpc = client(&core);
    allow(&rpc).await;

    let cap: ScreenCapability = rpc
        .call_as(methods::GET_SCREEN_CAPABILITY, json!({}))
        .await
        .expect("GetScreenCapability");

    #[cfg(not(target_os = "macos"))]
    {
        assert!(!cap.supported);
        assert!(!cap.can_share);
        assert_eq!(cap.display_count, 0);
        assert!(hide_screen_ui(&cap));
        let err = rpc
            .call(methods::START_SCREEN_SHARE, json!({}))
            .await
            .expect_err("unsupported start");
        assert!(err.to_string().contains("unsupported"));
    }

    let listed: ListDisplaysResult = rpc
        .call_as(methods::LIST_DISPLAYS, json!({}))
        .await
        .expect("ListDisplays");
    assert_eq!(listed.capability.supported, cap.supported);
    assert_eq!(
        listed.capability.display_count as usize,
        listed.displays.len()
    );
    assert_eq!(
        hide_screen_ui(&listed.capability),
        listed.capability.permission != ScreenPermission::Denied && !listed.capability.can_share
    );

    #[cfg(target_os = "macos")]
    {
        if !listed.capability.can_share {
            return;
        }
        let start: zeron_proto::screen::ScreenStart = rpc
            .call_as(methods::START_SCREEN_PREVIEW, json!({}))
            .await
            .expect("StartScreenPreview");
        let connect = rpc
            .call(methods::CONNECT_SCREEN, json!({ "sdp": start.offer.sdp }))
            .await
            .expect("ConnectScreen");
        let view_id = connect["sessionId"]
            .as_str()
            .expect("sessionId")
            .to_string();
        let mut stream = rpc
            .subscribe(methods::WATCH_SCREEN, json!({ "sessionId": view_id }))
            .await
            .expect("WatchScreen");
        let mut saw_frame = false;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(8);
        while tokio::time::Instant::now() < deadline {
            match tokio::time::timeout(Duration::from_millis(500), stream.recv()).await {
                Ok(Some(item)) => {
                    if item["data"].is_string() {
                        saw_frame = true;
                        break;
                    }
                    assert_ne!(item["status"], "failed", "local preview failed: {item}");
                }
                Ok(None) => break,
                Err(_) => {}
            }
        }

        // Turning sharing off ends the live session.
        rpc.call(
            methods::SET_SCREEN_SHARE_SETTINGS,
            json!({ "allowRemote": false }),
        )
        .await
        .expect("turn off");
        let stopped = tokio::time::timeout(Duration::from_secs(5), async {
            while let Some(item) = stream.recv().await {
                if item["status"] == "stopped" {
                    return true;
                }
            }
            true
        })
        .await
        .unwrap_or(false);
        let _ = rpc
            .call(methods::DISCONNECT_SCREEN, json!({ "sessionId": view_id }))
            .await;
        assert!(saw_frame, "local preview produced no H.264 frames");
        assert!(stopped, "turning sharing off must end the session");
    }
}

/// Reads the stream until a frame of the wanted orientation arrives.
#[cfg(target_os = "macos")]
async fn wait_for_frame(
    stream: &mut tokio::sync::mpsc::Receiver<Value>,
    portrait: bool,
) -> (u64, u64) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(12);
    while tokio::time::Instant::now() < deadline {
        let Ok(Some(item)) = tokio::time::timeout(Duration::from_millis(500), stream.recv()).await
        else {
            continue;
        };
        assert_ne!(item["status"], "failed", "share failed: {item}");
        let (Some(width), Some(height)) = (item["width"].as_u64(), item["height"].as_u64()) else {
            continue;
        };
        if item["data"].is_string() && (height > width) == portrait {
            return (width, height);
        }
    }
    panic!(
        "no {} frame arrived",
        if portrait { "portrait" } else { "landscape" }
    );
}

/// A share started with a viewport gets a display of its own, follows the view
/// when it changes shape, and leaves no display behind.
///
/// Makes real displays on the machine it runs on, so it runs only when asked:
/// `cargo test -p zeron-engine --test it virtual_screen -- --ignored --nocapture`.
#[cfg(target_os = "macos")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs the Screen Recording grant and creates virtual displays"]
async fn virtual_screen_share_follows_the_viewport_and_removes_its_display() {
    use zeron_proto::screen::{ScreenDisplay, ScreenStart, ScreenVirtualDisplay};

    async fn virtual_displays(rpc: &RpcClient) -> Vec<ScreenDisplay> {
        let listed: ListDisplaysResult = rpc
            .call_as(methods::LIST_DISPLAYS, json!({}))
            .await
            .expect("ListDisplays");
        listed
            .displays
            .into_iter()
            .filter(|display| display.is_virtual)
            .collect()
    }

    /// Polls until the host's virtual displays are exactly `sizes`.
    async fn wait_for_virtual_displays(rpc: &RpcClient, sizes: &[(u32, u32)]) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            let found = virtual_displays(rpc)
                .await
                .iter()
                .map(|display| (display.width, display.height))
                .collect::<Vec<_>>();
            if found == sizes {
                return;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "virtual displays are {found:?}, expected {sizes:?}"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// The picture is the shape of the view it was made for, near enough that
    /// the viewer covers its view with it (iOS stretches up to 1%).
    fn assert_fills(frame: (u64, u64), view: (u32, u32)) {
        let side = |side: u64| f64::from(u32::try_from(side).expect("frame side"));
        let sent = side(frame.0) / side(frame.1);
        let wanted = f64::from(view.0) / f64::from(view.1);
        assert!(
            (sent / wanted - 1.0).abs() < 0.005,
            "{}x{} frames do not fill a {}x{} view",
            frame.0,
            frame.1,
            view.0,
            view.1
        );
    }

    let tmp = tempfile::tempdir().expect("tempdir");
    let core = assemble(&tmp.path().join("data"));
    let rpc = client(&core);
    allow(&rpc).await;

    let listed: ListDisplaysResult = rpc
        .call_as(methods::LIST_DISPLAYS, json!({}))
        .await
        .expect("ListDisplays");
    assert!(
        listed.virtual_displays,
        "this Mac can make virtual displays"
    );
    assert!(listed.displays.iter().all(|display| !display.is_virtual));

    // An iPhone Duo's outer screen, all of it, held upright.
    let start: ScreenStart = rpc
        .call_as(
            methods::START_SCREEN_SHARE,
            json!({ "viewport": { "width": 466, "height": 678 } }),
        )
        .await
        .expect("StartScreenShare");
    assert_eq!(
        start.virtual_display,
        Some(ScreenVirtualDisplay {
            width: 660,
            height: 960,
            scale: 2
        })
    );
    wait_for_virtual_displays(&rpc, &[(660, 960)]).await;

    let connect = rpc
        .call(methods::CONNECT_SCREEN, json!({ "sdp": start.offer.sdp }))
        .await
        .expect("ConnectScreen");
    let view_id = connect["sessionId"]
        .as_str()
        .expect("sessionId")
        .to_string();
    let mut stream = rpc
        .subscribe(methods::WATCH_SCREEN, json!({ "sessionId": view_id }))
        .await
        .expect("WatchScreen");
    let upright = wait_for_frame(&mut stream, true).await;
    println!("portrait frames: {}x{}", upright.0, upright.1);
    assert_fills(upright, (466, 678));

    // Unfolded onto its inner screen and turned on its side: same session,
    // new display, the video follows.
    let started = std::time::Instant::now();
    let resized: ScreenVirtualDisplay = rpc
        .call_as(
            methods::RESIZE_SCREEN_DISPLAY,
            json!({ "sessionId": start.session_id, "viewport": { "width": 951, "height": 669 } }),
        )
        .await
        .expect("ResizeScreenDisplay");
    assert_eq!((resized.width, resized.height), (1188, 836));
    let sideways = wait_for_frame(&mut stream, false).await;
    assert_fills(sideways, (951, 669));
    println!(
        "landscape frames: {}x{}, {:?} after the resize was asked for",
        sideways.0,
        sideways.1,
        started.elapsed()
    );
    wait_for_virtual_displays(&rpc, &[(1188, 836)]).await;

    // A second Start joins the share and reports the display it is on.
    let joined: ScreenStart = rpc
        .call_as(methods::START_SCREEN_SHARE, json!({}))
        .await
        .expect("join");
    assert_eq!(joined.session_id, start.session_id);
    assert_eq!(joined.virtual_display, Some(resized));

    rpc.call(
        methods::STOP_SCREEN_SHARE,
        json!({ "sessionId": start.session_id }),
    )
    .await
    .expect("StopScreenShare");
    let _ = rpc
        .call(methods::DISCONNECT_SCREEN, json!({ "sessionId": view_id }))
        .await;
    let started = std::time::Instant::now();
    wait_for_virtual_displays(&rpc, &[]).await;
    println!("display removed {:?} after Stop", started.elapsed());
}

/// "Mirror, fitted": the share's display is the monitor's desktop while the
/// share runs, a resize points the monitor at the new display, and Stop gives
/// the monitor back before the display goes.
///
/// Takes over this machine's monitor, so it runs only when asked:
/// `cargo test -p zeron-engine --test it fitted_mirror -- --ignored --nocapture`.
#[cfg(target_os = "macos")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs the Screen Recording grant and mirrors this machine's monitor"]
async fn fitted_mirror_share_takes_over_the_monitor_and_gives_it_back() {
    use zeron_capture::{mirror_target_display, mirrored_display, unmirror_display};
    use zeron_proto::screen::ScreenStart;

    /// The monitor is reverted however the test ends.
    struct Revert(u32);
    impl Drop for Revert {
        fn drop(&mut self) {
            let _ = unmirror_display(self.0);
        }
    }

    /// Polls until the monitor mirrors what `wanted` accepts.
    async fn wait_for_mirror(physical: u32, wanted: impl Fn(Option<u32>) -> bool) -> Option<u32> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            let now = mirrored_display(physical);
            if wanted(now) {
                return now;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "display {physical} mirrors {now:?}"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    let physical = mirror_target_display(None).expect("a monitor to fit");
    assert_eq!(
        mirrored_display(physical),
        None,
        "the monitor already mirrors"
    );
    let _revert = Revert(physical);

    let tmp = tempfile::tempdir().expect("tempdir");
    let core = assemble(&tmp.path().join("data"));
    let rpc = client(&core);
    allow(&rpc).await;

    let listed: ListDisplaysResult = rpc
        .call_as(methods::LIST_DISPLAYS, json!({}))
        .await
        .expect("ListDisplays");
    assert!(listed.fitted_mirror, "this Mac can fit its monitor");

    let start: ScreenStart = rpc
        .call_as(
            methods::START_SCREEN_SHARE,
            json!({
                "displayId": physical,
                "viewport": { "width": 466, "height": 678 },
                "fitPhysical": true,
            }),
        )
        .await
        .expect("StartScreenShare");
    assert!(start.fitted_mirror);
    assert!(start.virtual_display.is_some());
    let first = wait_for_mirror(physical, |m| m.is_some()).await;
    println!("monitor {physical} mirrors display {first:?}");

    let connect = rpc
        .call(methods::CONNECT_SCREEN, json!({ "sdp": start.offer.sdp }))
        .await
        .expect("ConnectScreen");
    let view_id = connect["sessionId"]
        .as_str()
        .expect("sessionId")
        .to_string();
    let mut stream = rpc
        .subscribe(methods::WATCH_SCREEN, json!({ "sessionId": view_id }))
        .await
        .expect("WatchScreen");
    let upright = wait_for_frame(&mut stream, true).await;
    println!("portrait frames: {}x{}", upright.0, upright.1);

    let started = std::time::Instant::now();
    rpc.call(
        methods::RESIZE_SCREEN_DISPLAY,
        json!({ "sessionId": start.session_id, "viewport": { "width": 951, "height": 669 } }),
    )
    .await
    .expect("ResizeScreenDisplay");
    let second = wait_for_mirror(physical, |m| m.is_some() && m != first).await;
    let sideways = wait_for_frame(&mut stream, false).await;
    println!(
        "monitor {physical} mirrors display {second:?}; landscape frames {}x{} {:?} after the resize",
        sideways.0,
        sideways.1,
        started.elapsed()
    );

    let started = std::time::Instant::now();
    rpc.call(
        methods::STOP_SCREEN_SHARE,
        json!({ "sessionId": start.session_id }),
    )
    .await
    .expect("StopScreenShare");
    let _ = rpc
        .call(methods::DISCONNECT_SCREEN, json!({ "sessionId": view_id }))
        .await;
    wait_for_mirror(physical, |m| m.is_none()).await;
    println!(
        "monitor {physical} reverted {:?} after Stop",
        started.elapsed()
    );
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let listed: ListDisplaysResult = rpc
            .call_as(methods::LIST_DISPLAYS, json!({}))
            .await
            .expect("ListDisplays");
        if listed.displays.iter().all(|display| !display.is_virtual)
            && listed.displays.iter().any(|display| display.id == physical)
        {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "displays after Stop: {:?}",
            listed.displays
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}
