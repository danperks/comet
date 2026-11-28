//! GetSpaceIcon RPC: the owning device scans its own folder, the folder comes
//! from the space row (never the caller), and "no icon" is a normal reply.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde_json::json;
use std::sync::Arc;
use zeron_engine::{EngineCore, HarnessRegistry};
use zeron_proto::HarnessId;
use zeron_proto::space_icon::{SpaceIconKind, SpaceIconReply, methods::GET_SPACE_ICON};
use zeron_rpc::methods;

fn assemble(dir: &std::path::Path) -> EngineCore {
    std::fs::create_dir_all(dir).expect("data dir");
    EngineCore::assemble(dir, Arc::new(HarnessRegistry::new()), HarnessId::Mock, None)
        .expect("engine assembles")
}

async fn create_space(client: &zeron_rpc::RpcClient, id: &str, device_id: &str, path: &str) {
    client
        .call(
            methods::MUTATE,
            json!({
                "op": "createSpace",
                "spaceId": id,
                "deviceId": device_id,
                "path": path,
                "name": format!("Name of {id}"),
            }),
        )
        .await
        .expect("create space");
}

async fn space_icon(client: &zeron_rpc::RpcClient, space_id: &str) -> SpaceIconReply {
    serde_json::from_value(
        client
            .call(GET_SPACE_ICON, json!({ "spaceId": space_id }))
            .await
            .expect("GetSpaceIcon"),
    )
    .expect("decode GetSpaceIcon")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn resolves_a_web_projects_favicon_and_caches_the_verdict() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let folder = tmp.path().join("site");
    std::fs::create_dir_all(folder.join("public")).unwrap();
    // A manifest at the top is what makes this a project rather than a drawer of
    // other projects — see `SpaceScan::root_is_project`.
    std::fs::write(folder.join("package.json"), b"{}").unwrap();
    std::fs::write(folder.join("public/favicon.svg"), b"<svg/>").unwrap();

    let core = assemble(&tmp.path().join("data"));
    let client = zeron_rpc::memory_client(core.rpc_service());
    create_space(
        &client,
        "space-site",
        &core.device_id,
        &folder.to_string_lossy(),
    )
    .await;

    let reply = space_icon(&client, "space-site").await;
    assert_eq!(reply.space_id, "space-site");
    let icon = reply.icon.expect("favicon resolved");
    assert_eq!(icon.kind, SpaceIconKind::Web);
    assert_eq!(icon.mime, "image/svg+xml");
    assert_eq!(icon.rel_path, "public/favicon.svg");
    assert_eq!(BASE64.decode(icon.base64).unwrap(), b"<svg/>");

    // Second ask is served from the stored verdict: the icon that appeared in
    // between is deliberately not picked up until a session rechecks it.
    std::fs::write(folder.join("favicon.png"), b"newer").unwrap();
    let again = space_icon(&client, "space-site").await;
    assert_eq!(
        again.icon.expect("cached").rel_path,
        "public/favicon.svg",
        "verdicts are cached per folder"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_plain_folder_replies_with_no_icon() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let folder = tmp.path().join("plain");
    std::fs::create_dir_all(folder.join("src")).unwrap();
    std::fs::write(folder.join("src/main.rs"), b"fn main() {}").unwrap();

    let core = assemble(&tmp.path().join("data"));
    let client = zeron_rpc::memory_client(core.rpc_service());
    create_space(
        &client,
        "space-plain",
        &core.device_id,
        &folder.to_string_lossy(),
    )
    .await;

    assert!(
        space_icon(&client, "space-plain").await.icon.is_none(),
        "nothing to show is a normal answer"
    );
}

/// The favicon a site *declares* is the site's own answer about itself, so it
/// beats an incidental one sitting in a more conventional place.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_favicon_the_site_declares_wins() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let folder = tmp.path().join("declared");
    std::fs::create_dir_all(folder.join("public/brand")).unwrap();
    std::fs::write(folder.join("package.json"), b"{}").unwrap();
    std::fs::write(folder.join("public/favicon.ico"), b"scaffold").unwrap();
    std::fs::write(folder.join("public/brand/mark.png"), b"the real mark").unwrap();
    std::fs::write(
        folder.join("public/index.html"),
        br#"<!doctype html><html><head>
             <link rel="stylesheet" href="/app.css">
             <link rel="icon" type="image/png" href="/brand/mark.png">
           </head><body></body></html>"#,
    )
    .unwrap();

    let core = assemble(&tmp.path().join("data"));
    let client = zeron_rpc::memory_client(core.rpc_service());
    create_space(
        &client,
        "space-declared",
        &core.device_id,
        &folder.to_string_lossy(),
    )
    .await;

    let icon = space_icon(&client, "space-declared")
        .await
        .icon
        .expect("declared icon resolved");
    assert_eq!(icon.rel_path, "public/brand/mark.png");
    assert_eq!(BASE64.decode(icon.base64).unwrap(), b"the real mark");
}

/// A folder that just holds other projects — a home directory — has no mark of
/// its own, and must not borrow one of its children's.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_folder_of_projects_does_not_borrow_a_childs_icon() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let child = home.join("Projects/some-site");
    std::fs::create_dir_all(child.join("public")).unwrap();
    std::fs::write(child.join("package.json"), b"{}").unwrap();
    std::fs::write(child.join("public/favicon.svg"), b"the child's mark").unwrap();
    std::fs::create_dir_all(home.join("Downloads")).unwrap();
    std::fs::write(home.join("Downloads/Icon.png"), b"a download").unwrap();

    let core = assemble(&tmp.path().join("data"));
    let client = zeron_rpc::memory_client(core.rpc_service());
    create_space(
        &client,
        "space-home",
        &core.device_id,
        &home.to_string_lossy(),
    )
    .await;

    assert!(
        space_icon(&client, "space-home").await.icon.is_none(),
        "a container folder keeps the monogram"
    );
}

/// The scan target is the space row's own path, on this device. A caller
/// cannot name a folder, or a space another device owns, and have this device
/// read images out of it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unknown_foreign_and_caller_supplied_paths_are_refused() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let elsewhere = tmp.path().join("elsewhere");
    std::fs::create_dir_all(&elsewhere).unwrap();
    std::fs::write(elsewhere.join("favicon.png"), b"private").unwrap();

    let core = assemble(&tmp.path().join("data"));
    let client = zeron_rpc::memory_client(core.rpc_service());

    assert!(
        client
            .call(GET_SPACE_ICON, json!({ "spaceId": "nope" }))
            .await
            .is_err(),
        "unknown space must not scan anything"
    );

    create_space(
        &client,
        "space-theirs",
        "other-device",
        &elsewhere.to_string_lossy(),
    )
    .await;
    assert!(
        client
            .call(GET_SPACE_ICON, json!({ "spaceId": "space-theirs" }))
            .await
            .is_err(),
        "a space another device owns is not this device's folder to read"
    );

    let folder = tmp.path().join("mine");
    std::fs::create_dir_all(&folder).unwrap();
    create_space(
        &client,
        "space-mine",
        &core.device_id,
        &folder.to_string_lossy(),
    )
    .await;
    let reply: SpaceIconReply = serde_json::from_value(
        client
            .call(
                GET_SPACE_ICON,
                json!({ "spaceId": "space-mine", "path": elsewhere.to_string_lossy() }),
            )
            .await
            .expect("GetSpaceIcon"),
    )
    .expect("decode");
    assert!(
        reply.icon.is_none(),
        "a path in the params must be ignored in favour of the space row"
    );
}

async fn space_icon_known(
    client: &zeron_rpc::RpcClient,
    space_id: &str,
    known: &str,
) -> SpaceIconReply {
    serde_json::from_value(
        client
            .call(
                GET_SPACE_ICON,
                json!({ "spaceId": space_id, "known": known }),
            )
            .await
            .expect("GetSpaceIcon"),
    )
    .expect("decode GetSpaceIcon")
}

/// A project is walked once; a new session in it is when the verdict is looked
/// at again. Once the verdict is due, the better candidate that appeared since
/// replaces it, and a viewer still holding the old fingerprint gets the new
/// bytes while an up-to-date one gets `unchanged`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_new_session_rechecks_the_projects_icon() {
    if !crate::support::in_own_process("space_icon::a_new_session_rechecks_the_projects_icon") {
        return;
    }
    let tmp = tempfile::tempdir().expect("tempdir");
    let folder = tmp.path().join("app");
    std::fs::create_dir_all(folder.join("public")).unwrap();
    std::fs::write(folder.join("package.json"), b"{}").unwrap();
    std::fs::write(folder.join("public/logo.png"), b"loose").unwrap();

    let data = tmp.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let registry = HarnessRegistry::new();
    registry.register(Arc::new(zeron_harness::mock::MockHarness {
        script: vec![],
    }));
    let core = EngineCore::assemble(&data, Arc::new(registry), HarnessId::Mock, None)
        .expect("engine assembles");
    let client = zeron_rpc::memory_client(core.rpc_service());
    create_space(
        &client,
        "space-app",
        &core.device_id,
        &folder.to_string_lossy(),
    )
    .await;

    let first = space_icon(&client, "space-app").await;
    assert_eq!(first.icon.expect("logo").rel_path, "public/logo.png");
    let known = first.fingerprint.expect("fingerprint");
    let again = space_icon_known(&client, "space-app", &known).await;
    assert!(again.unchanged && again.icon.is_none(), "nothing to resend");

    // A better mark appears. Asking alone does not walk the folder again.
    std::fs::write(folder.join("favicon.svg"), b"<svg/>").unwrap();
    assert_eq!(
        space_icon(&client, "space-app")
            .await
            .icon
            .unwrap()
            .rel_path,
        "public/logo.png"
    );

    // Every verdict is due; a session starting in the project rechecks it.
    // This test runs in its own process, so the override cannot leak into
    // another test's expectations.
    unsafe { std::env::set_var("ZERON_SPACE_ICON_RECHECK_SECS", "0") };
    client
        .call(
            methods::MUTATE,
            json!({ "op": "createChat", "chatId": "chat-icon", "spaceId": "space-app" }),
        )
        .await
        .expect("create chat");
    core.workspace
        .rename_chat("chat-icon", "Pre-titled")
        .expect("rename chat");
    core.doc_host
        .queue_command(
            "chat-icon",
            zeron_doc::SessionCommandPayload::Run {
                request: zeron_proto::RunRequest {
                    env: Default::default(),
                    prompt: "hello".into(),
                    harness: None,
                    model: None,
                    reasoning: None,
                    model_options: Default::default(),
                    cwd: folder.to_string_lossy().into_owned(),
                    sandbox: zeron_proto::SandboxLevel::WorkspaceWrite,
                    auto_approve: true,
                    attachments: Vec::new(),
                    worktree: None,
                    resume: None,
                    mcp: None,
                    access: Default::default(),
                    extra_mcp: Vec::new(),
                    zeron_mcp_only: false,
                    plan: false,
                    code_mode: false,
                },
                message_id: "m-1".into(),
            },
        )
        .expect("queue run");

    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
    let fresh = loop {
        let reply = space_icon_known(&client, "space-app", &known).await;
        if !reply.unchanged {
            break reply;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the session start never rechecked the icon"
        );
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    };
    assert_eq!(fresh.icon.expect("new icon").rel_path, "favicon.svg");
    assert_ne!(fresh.fingerprint.as_deref(), Some(known.as_str()));
}
