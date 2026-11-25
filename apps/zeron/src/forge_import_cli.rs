//! `zeron import-forge`: bring a Forge workspace (`~/.comet-native`) into the
//! running engine's workspace. The engine does the work (see
//! `zeron_engine::forge_import`); this asks it over IPC and prints the outcome.

use std::path::PathBuf;

pub use zeron_cli::ForgeImportArgs as Args;

pub async fn run(ipc_port: u16, data_dir: &std::path::Path, args: Args) -> anyhow::Result<()> {
    let client = zeron_rpc::connect_ipc(ipc_port, Some(data_dir))
        .await
        .map_err(|e| {
            anyhow::anyhow!("no engine listening on 127.0.0.1:{ipc_port} ({e}) — is zeron running?")
        })?;
    let method = if args.dry_run {
        zeron_engine::forge_import::methods::PREVIEW_FORGE_IMPORT
    } else {
        zeron_engine::forge_import::methods::IMPORT_FORGE_WORKSPACE
    };
    let params = serde_json::json!({
        "source": expand_home(&args.source),
        "skipArchived": args.skip_archived,
        "limit": args.limit,
        "hostedBy": args.hosted_by,
    });
    let summary = client
        .call(method, params)
        .await
        .map_err(|e| anyhow::anyhow!("{method} failed: {e}"))?;
    let count = |key: &str| summary.get(key).and_then(|v| v.as_u64()).unwrap_or(0);
    let verb = if args.dry_run {
        "would import"
    } else {
        "imported"
    };
    println!(
        "{} {verb}: {} spaces ({} already here), {} chats ({} already here, {} without a transcript), {} messages, {} uploads",
        summary
            .get("source")
            .and_then(|v| v.as_str())
            .unwrap_or("Forge"),
        count("spacesImported"),
        count("spacesSkipped"),
        count("chatsImported"),
        count("chatsSkipped"),
        count("chatsWithoutTranscript"),
        count("messages"),
        count("uploadsCopied"),
    );
    if let Some(dropped) = summary.get("droppedParts").and_then(|v| v.as_object())
        && !dropped.is_empty()
    {
        let kinds: Vec<String> = dropped.iter().map(|(k, n)| format!("{k} ×{n}")).collect();
        println!("dropped part kinds: {}", kinds.join(", "));
    }
    let errors = summary.get("errors").and_then(|v| v.as_array());
    for error in errors.into_iter().flatten() {
        eprintln!("error: {}", error.as_str().unwrap_or_default());
    }
    if errors.is_some_and(|e| !e.is_empty()) {
        anyhow::bail!("import finished with errors");
    }
    Ok(())
}

fn expand_home(path: &str) -> PathBuf {
    match path.strip_prefix("~/") {
        Some(rest) => std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_default()
            .join(rest),
        None => PathBuf::from(path),
    }
}
